//! The semantic executor: a scenario under `TestAppContext`, without a GPU.
//!
//! It runs in the light theme at regular width, with the same acts, expectations, and frame rules as the runner. Call it from an app
//! test over every registered scenario, so CI and machines without a usable GPU still check
//! what each scenario expects.

use crate::app::{FrameSpec, HookError, Mounted, VerifyApp};
use crate::driver;
use crate::outline::{self, Heading};
use crate::pristine::Pristine;
use crate::report::Failure;
use crate::scenario::{Appearance, Scenario, WidthClass};
use gpui::{Bounds, TestAppContext, VisualTestContext, WindowBounds, WindowOptions, point, px};

/// Mounts `scenario`, runs its acts, and returns every failure, as the runner reports them.
///
/// As under the runner, the frame starts from `pristine`: `HOME` (the home given to
/// [`VerifyApp::prepare`]) as it was when `pristine` was captured, and the frame's own copy of
/// the data template (as `--data-dir` gives the runner), so what one scenario writes into
/// either never reaches the next. Capture `pristine`, then call [`VerifyApp::prepare`] once on
/// `cx`, before the first scenario.
pub fn run_scenario<A: VerifyApp>(
    scenario: &Scenario<A::Route, A::Seed, A::Fault>,
    pristine: &Pristine,
    cx: &TestAppContext,
) -> Result<Vec<Failure>, HookError> {
    let appearance = Appearance::Light;
    let width = WidthClass::Regular;
    let name = scenario.id.frame_name(appearance, width);
    let data_dir = pristine.begin(&name)?;
    let spec = FrameSpec {
        scenario,
        appearance,
        width,
        data_dir: &data_dir,
    };
    let checked = check::<A, _>(&spec, cx, |_| ());
    let finished = pristine.finish(&name);
    let (failures, ()) = checked?;
    finished?;
    Ok(failures)
}

/// Mounts `scenario`, runs its acts, and returns the headings of its last frame in reading
/// order ([`outline::headings`]), with accessibility on as a screen reader turns it on.
///
/// Acts and expectations that fail are [`run_scenario`]'s to report; the outline is of
/// whatever frame the scenario ends on.
pub fn scenario_outline<A: VerifyApp>(
    scenario: &Scenario<A::Route, A::Seed, A::Fault>,
    pristine: &Pristine,
    cx: &TestAppContext,
) -> Result<Vec<Heading>, HookError> {
    let appearance = Appearance::Light;
    let width = WidthClass::Regular;
    let name = scenario.id.frame_name(appearance, width);
    let data_dir = pristine.begin(&name)?;
    let spec = FrameSpec {
        scenario,
        appearance,
        width,
        data_dir: &data_dir,
    };
    let checked = check::<A, _>(&spec, cx, |window| {
        window.update(|window, _| window.force_a11y_active_for_tests(true));
        window.run_until_parked();
        window.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.last_a11y_tree().map(outline::headings)
        })
    });
    let finished = pristine.finish(&name);
    let (_, headings) = checked?;
    finished?;
    Ok(headings.ok_or("no accessibility tree was built")?)
}

/// Runs the frame, then `after` on its window before the window closes.
fn check<A: VerifyApp, T>(
    spec: &FrameSpec<'_, A::Route, A::Seed, A::Fault>,
    cx: &TestAppContext,
    after: impl FnOnce(&mut VisualTestContext) -> T,
) -> Result<(Vec<Failure>, T), HookError> {
    cx.update(|cx| A::before_window(spec, cx))?;
    let mut mounted = None;
    let handle = cx.update(|cx| {
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    A::window_size(spec.width),
                ))),
                ..WindowOptions::default()
            },
            |window, cx| {
                let Mounted {
                    root,
                    state,
                    seeded,
                } = A::mount(spec, window, cx);
                mounted = Some((state, seeded));
                root
            },
        )
    })?;
    let (state, seeded) = mounted.ok_or("the window was built without its root")?;
    let mut window = VisualTestContext::from_window(handle.into(), cx);
    let checked = seeded.and_then(|()| {
        let checked = driver::check(
            &mut window,
            &spec.scenario.acts,
            &spec.scenario.expect,
            A::is_empty_state,
        )?;
        Ok((checked.failures, after(&mut window)))
    });
    // The next scenario opens another copy of the same data: this one must let it go.
    window.update(|window, cx| {
        A::unmount(state, cx);
        window.remove_window();
    });
    window.run_until_parked();
    checked
}
