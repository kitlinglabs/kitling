//! The semantic executor: a scenario under `TestAppContext`, without a GPU.
//!
//! It runs in the light theme at regular width, with the same acts, expectations, and frame rules as the runner. Call it from an app
//! test over every registered scenario, so CI and machines without a usable GPU still check
//! what each scenario expects.

use crate::app::{FrameSpec, HookError, Mounted, VerifyApp};
use crate::driver;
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
///
/// # Errors
///
/// Fails when `HOME` cannot be restored, the data cannot be copied, the window cannot open or
/// be entered, or a hook fails.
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
    let checked = check::<A>(&spec, cx);
    let finished = pristine.finish(&name);
    let failures = checked?;
    finished?;
    Ok(failures)
}

fn check<A: VerifyApp>(
    spec: &FrameSpec<'_, A::Route, A::Seed, A::Fault>,
    cx: &TestAppContext,
) -> Result<Vec<Failure>, HookError> {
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
        Ok(driver::check(
            &mut window,
            &spec.scenario.acts,
            &spec.scenario.expect,
            A::is_empty_state,
        )?)
    });
    // The next scenario opens another copy of the same data: this one must let it go.
    window.update(|window, cx| {
        A::unmount(state, cx);
        window.remove_window();
    });
    window.run_until_parked();
    Ok(checked?.failures)
}
