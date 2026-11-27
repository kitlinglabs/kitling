//! `<app> verify`: renders scenarios on the real platform, offscreen, inside a sandbox, and
//! reports each frame as a JSON line.
//!
//! It runs as a mode of the app's own binary because GPUI's macOS platform must be created on
//! the main thread: the app's `main` calls [`main`] first, before any of its own startup (log
//! files, preferences, services), and exits with its code.

use crate::app::{AppScenario, FrameSpec, HookError, Mounted, VerifyApp};
use crate::cli::{self, Command, RunOptions, Selection, Shots};
use crate::driver::{self, PlatformWindow, WindowGone};
use crate::frame::{FrameNode, a11y_summary};
use crate::logs::LogCapture;
use crate::platform::SandboxedPlatform;
use crate::pristine::Pristine;
use crate::report::{self, EXIT_RUNTIME, EXIT_USAGE, Failure, ResultLine, Shot, Status, Summary};
use crate::sandbox::{self, Sandbox};
use crate::scenario::{self, InvalidRegistry, InvalidScenarioId, Scenario};
use gpui::{AnyWindowHandle, Pixels, Size, VisualTestAppContext};
use image::RgbaImage;
use std::cell::Cell;
use std::ffi::OsString;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

/// Why a frame could not run. The frame is reported with status `error`.
#[derive(Debug, thiserror::Error)]
enum FrameError {
    #[error(transparent)]
    Hook(HookError),
    #[error("window: {0}")]
    Window(#[from] anyhow::Error),
    #[error(transparent)]
    Gone(#[from] WindowGone),
    #[error("the window was built without its root")]
    NotMounted,
    #[error("preparing the frame's data: {0}")]
    Data(#[from] std::io::Error),
    #[error("writing {path:?}: {message}")]
    Write { path: PathBuf, message: String },
    /// The window came out smaller than the frame's size, so every rule about the viewport
    /// would fail for the display rather than the app.
    #[error(
        "display too small: asked for {}x{}, got {}x{}",
        .requested.width.as_f32(),
        .requested.height.as_f32(),
        .actual.width.as_f32(),
        .actual.height.as_f32()
    )]
    WindowClamped {
        requested: Size<Pixels>,
        actual: Size<Pixels>,
    },
}

/// Why the selection could not be read. Exits with the usage code.
#[derive(Debug, thiserror::Error)]
enum SelectionError {
    #[error("reading {path:?}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path:?} is not a scenario: {source}")]
    Parse {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("the scenario registry is invalid: {0}")]
    RegistryId(#[from] InvalidScenarioId),
    #[error("the scenario registry is invalid: {0}")]
    Registry(#[from] InvalidRegistry),
}

/// Runs the command whose arguments follow `verify`, and returns the process exit code.
///
/// The code is `0` when every frame passed, `4` when any failed, `2` for a usage error or a
/// refused sandbox, and `7` when any frame (or the runner) could not run.
#[must_use]
pub fn main<A: VerifyApp>(args: impl IntoIterator<Item = OsString>) -> i32 {
    let identity = A::identity();
    let program = identity.program;
    let command = match cli::parse(args) {
        Ok(command) => command,
        Err(error) => {
            eprintln!("{program}: {error}\n{}", usage(program));
            return EXIT_USAGE;
        }
    };
    match command {
        Command::List(selection) => match scenarios::<A>(&selection) {
            Ok(scenarios) => {
                for scenario in scenarios {
                    println!(
                        "{}",
                        report::scenario_line(identity.schema, scenario.id.as_str())
                    );
                }
                0
            }
            Err(error) => {
                eprintln!("{program}: {error}");
                EXIT_USAGE
            }
        },
        Command::Run(options) => run::<A>(&options, identity.schema, program),
    }
}

fn usage(program: &str) -> String {
    format!(
        "usage: {program} --sandbox <dir> --data-dir <dir> --out <dir> [--scenario <glob>]... \
         [--adhoc <file.json>] [--themes light,dark] [--widths compact,regular] [--no-shots] \
         [--list]"
    )
}

fn scenarios<A: VerifyApp>(selection: &Selection) -> Result<Vec<AppScenario<A>>, SelectionError> {
    match selection {
        Selection::Registry(globs) => {
            let registered = A::scenarios()?;
            scenario::validate_registry(&registered)?;
            Ok(scenario::select(registered, globs))
        }
        Selection::AdHoc(path) => {
            let json = std::fs::read_to_string(path).map_err(|source| SelectionError::Read {
                path: path.clone(),
                source,
            })?;
            let scenario = serde_json::from_str(&json).map_err(|source| SelectionError::Parse {
                path: path.clone(),
                source,
            })?;
            Ok(vec![scenario])
        }
    }
}

fn run<A: VerifyApp>(options: &RunOptions, schema: &'static str, program: &str) -> i32 {
    let policy = A::sandbox_policy();
    let sandbox = match sandbox::admit(|name| std::env::var_os(name), &options.paths, &policy) {
        Ok(sandbox) => sandbox,
        Err(refusal) => {
            eprintln!("{program}: refusing to run: {refusal}");
            return EXIT_USAGE;
        }
    };
    let scenarios = match scenarios::<A>(&options.selection) {
        Ok(scenarios) => scenarios,
        Err(error) => {
            eprintln!("{program}: {error}");
            return EXIT_USAGE;
        }
    };
    let logs = match LogCapture::install() {
        Ok(logs) => logs,
        Err(error) => {
            eprintln!("{program}: cannot capture logs: {error}");
            return EXIT_RUNTIME;
        }
    };
    // Every frame starts from this: what one frame changes never reaches the next.
    let pristine = match Pristine::capture(&sandbox.root, &sandbox.home, &sandbox.data_dir) {
        Ok(pristine) => pristine,
        Err(error) => {
            eprintln!("{program}: cannot snapshot the sandbox: {error}");
            return EXIT_RUNTIME;
        }
    };

    let started = Instant::now();
    let mut cx = VisualTestAppContext::with_asset_source(
        Rc::new(SandboxedPlatform::new(gpui_platform::current_platform(
            false,
        ))),
        A::assets(),
    );
    if let Err(error) = cx.update(|cx| A::prepare(&sandbox.home, cx)) {
        eprintln!("{program}: cannot prepare the app: {error}");
        return EXIT_RUNTIME;
    }
    eprintln!(
        "{program}: platform ready in {} ms",
        started.elapsed().as_millis()
    );

    // Screenshots are encoded and lines printed on their own thread, in frame order, while the
    // foreground thread renders the next frame. The bound caps how many images wait in memory.
    let (reported, to_write) = mpsc::sync_channel(2);
    let writer = thread::spawn(move || write_reported(&to_write));
    let mut scale_factor = None;
    for scenario in &scenarios {
        for &appearance in &options.themes {
            for &width in options
                .widths
                .iter()
                .filter(|width| scenario.runs_at(**width))
            {
                let frame_started = Instant::now();
                logs.take();
                let frame = Frame {
                    scenario,
                    appearance,
                    width,
                    shots: options.shots,
                    sandbox: &sandbox,
                    pristine: &pristine,
                    pending_shot: Cell::default(),
                };
                let (mut line, scale) = frame.report::<A>(&mut cx, schema);
                scale_factor = scale.or(scale_factor);
                line.logs = logs.take();
                eprintln!(
                    "{program}: {} {} {}: {:?} in {} ms",
                    scenario.id,
                    appearance.as_str(),
                    width.as_str(),
                    line.status,
                    frame_started.elapsed().as_millis()
                );
                // Fails only when the writer has gone, which joining it reports below.
                let _ = reported.send(Reported {
                    line,
                    shot: frame.pending_shot.take(),
                });
            }
        }
    }
    drop(reported);
    let Ok(summary) = writer.join() else {
        eprintln!("{program}: the screenshot writer panicked");
        return EXIT_RUNTIME;
    };
    println!(
        "{}",
        report::summary_line(schema, &summary, &fingerprint(scale_factor))
    );
    eprintln!(
        "{program}: finished in {} ms",
        started.elapsed().as_millis()
    );
    summary.exit_code()
}

/// One scenario × theme × width.
struct Frame<'a, R, S, F> {
    scenario: &'a Scenario<R, S, F>,
    appearance: crate::scenario::Appearance,
    width: crate::scenario::WidthClass,
    shots: Shots,
    sandbox: &'a Sandbox,
    pristine: &'a Pristine,
    /// The screenshot [`Frame::capture`] took, still to be written.
    pending_shot: Cell<Option<PendingShot>>,
}

/// A screenshot and where to write it.
struct PendingShot {
    path: PathBuf,
    image: RgbaImage,
}

/// A reported frame, waiting for its screenshot to be written before its line is printed.
struct Reported {
    line: ResultLine,
    shot: Option<PendingShot>,
}

/// Writes each frame's screenshot, then prints its line, in frame order, and returns the
/// run's tally. A screenshot that can't be written makes its frame an error, as a failed
/// capture does.
fn write_reported(frames: &mpsc::Receiver<Reported>) -> Summary {
    let mut summary = Summary::default();
    for Reported { mut line, shot } in frames {
        if let Some(PendingShot { path, image }) = shot
            && let Err(error) = image.save(&path)
        {
            line.shot = None;
            fail(
                &mut line,
                &FrameError::Write {
                    path,
                    message: error.to_string(),
                },
            );
        }
        summary.record(line.status);
        println!("{}", report::result_line(&line));
    }
    summary
}

/// Marks `line` as a frame that could not run, because of `error`.
fn fail(line: &mut ResultLine, error: &FrameError) {
    line.status = Status::Error;
    line.failures.push(Failure {
        expectation: "scenario runs".to_owned(),
        actual: error.to_string(),
    });
}

/// Whether the window got the size the frame asked for. Verify windows opt out of being fitted
/// to the screen; if a platform shrinks one anyway (a CI runner's 1024x768 display), the frame
/// is an error naming the display, not a page of viewport rule failures.
fn window_fits(requested: Size<Pixels>, actual: Size<Pixels>) -> Result<(), FrameError> {
    let differs = |asked: Pixels, got: Pixels| (asked.as_f32() - got.as_f32()).abs() >= 0.5;
    if differs(requested.width, actual.width) || differs(requested.height, actual.height) {
        Err(FrameError::WindowClamped { requested, actual })
    } else {
        Ok(())
    }
}

impl<R, S, F> Frame<'_, R, S, F> {
    /// The frame's name ([`crate::scenario::ScenarioId::frame_name`]).
    fn name(&self) -> String {
        self.scenario.id.frame_name(self.appearance, self.width)
    }

    /// Runs the frame and reports it as a result line, with the window's scale factor when the
    /// frame ran.
    fn report<A: VerifyApp<Route = R, Seed = S, Fault = F>>(
        &self,
        cx: &mut VisualTestAppContext,
        schema: &'static str,
    ) -> (ResultLine, Option<f32>) {
        let mut line = report::result(
            schema,
            self.scenario.id.as_str(),
            self.appearance.as_str(),
            self.width.as_str(),
        );
        match self.check::<A>(cx, &mut line) {
            Ok(scale) => (line, Some(scale)),
            Err(error) => {
                fail(&mut line, &error);
                (line, None)
            }
        }
    }

    /// Mounts, settles, checks, and captures the frame into `line`, then closes its window.
    /// Returns the window's scale factor.
    fn check<A: VerifyApp<Route = R, Seed = S, Fault = F>>(
        &self,
        cx: &mut VisualTestAppContext,
        line: &mut ResultLine,
    ) -> Result<f32, FrameError> {
        // `HOME` as it was before the first frame, and this frame's own copy of the data.
        let name = self.name();
        let data_dir = self.pristine.begin(&name)?;
        let spec = FrameSpec {
            scenario: self.scenario,
            appearance: self.appearance,
            width: self.width,
            data_dir: &data_dir,
        };
        let checked = self.check_with::<A>(&spec, cx, line);
        let finished = self.pristine.finish(&name);
        let scale = checked?;
        finished?;
        Ok(scale)
    }

    fn check_with<A: VerifyApp<Route = R, Seed = S, Fault = F>>(
        &self,
        spec: &FrameSpec<'_, R, S, F>,
        cx: &mut VisualTestAppContext,
        line: &mut ResultLine,
    ) -> Result<f32, FrameError> {
        cx.update(|cx| A::before_window(spec, cx))
            .map_err(FrameError::Hook)?;
        let mut mounted = None;
        let requested = A::window_size(spec.width);
        let handle = cx.open_offscreen_window(requested, |window, cx| {
            let Mounted {
                root,
                state,
                seeded,
            } = A::mount(spec, window, cx);
            mounted = Some((state, seeded));
            root
        })?;
        let window: AnyWindowHandle = handle.into();
        let (state, seeded) = mounted.ok_or(FrameError::NotMounted)?;
        let result = seeded
            .map_err(FrameError::Hook)
            .and_then(|()| {
                let actual = cx.update_window(window, |_, window, _| window.viewport_size())?;
                window_fits(requested, actual)
            })
            .and_then(|()| self.check_window(spec, cx, window, line, A::is_empty_state));
        // The next frame opens another copy of the same data: this one must let it go.
        cx.update(|cx| A::unmount(state, cx));
        let closed = cx.update_window(window, |_, window, _| window.remove_window());
        cx.run_until_parked();
        let scale = result?;
        closed?;
        Ok(scale)
    }

    fn check_window(
        &self,
        spec: &FrameSpec<'_, R, S, F>,
        cx: &mut VisualTestAppContext,
        window: AnyWindowHandle,
        line: &mut ResultLine,
        is_empty_state: fn(&FrameNode) -> bool,
    ) -> Result<f32, FrameError> {
        let checked = driver::check(
            &mut PlatformWindow::new(cx, window),
            &spec.scenario.acts,
            &spec.scenario.expect,
            is_empty_state,
        )?;
        line.settled = checked.settled;
        line.failures = checked.failures;
        // What macOS serves VoiceOver, after `accesskit_macos` mapped the tree checked above.
        #[cfg(target_os = "macos")]
        line.failures
            .extend(cx.update_window(window, |_, window, _| {
                crate::ax_native::frame_failures(window)
            })?);
        line.a11y_summary = a11y_summary(&checked.nodes);
        if self.shots == Shots::Capture {
            line.shot = Some(self.capture(cx, window)?);
        }
        line.status = if line.failures.is_empty() {
            Status::Pass
        } else {
            Status::Fail
        };
        Ok(checked.scale_factor)
    }

    fn capture(
        &self,
        cx: &mut VisualTestAppContext,
        window: AnyWindowHandle,
    ) -> Result<Shot, FrameError> {
        let image = cx.capture_screenshot(window)?;
        let path = self.sandbox.out.join(format!("{}.png", self.name()));
        let shot = Shot {
            path: path.display().to_string(),
            width: image.width(),
            height: image.height(),
        };
        self.pending_shot.set(Some(PendingShot { path, image }));
        Ok(shot)
    }
}

/// `<os>-<version>/<chip>/<scale>x`: what decides whether two runs' pixels are comparable.
fn fingerprint(scale_factor: Option<f32>) -> String {
    let scale = scale_factor.map_or_else(|| "unknown".to_owned(), |scale| format!("{scale}x"));
    let (os, chip) = machine();
    format!("{os}/{chip}/{scale}")
}

#[cfg(target_os = "macos")]
fn machine() -> (String, String) {
    let version = command_output("sw_vers", &["-productVersion"]);
    let chip = command_output("sysctl", &["-n", "machdep.cpu.brand_string"]);
    (
        format!("macos-{}", slug(version.as_deref())),
        slug(chip.as_deref()),
    )
}

#[cfg(target_os = "linux")]
fn machine() -> (String, String) {
    let release = std::fs::read_to_string("/etc/os-release").ok();
    let field = |name: &str| {
        release.as_deref().and_then(|release| {
            release.lines().find_map(|line| {
                line.strip_prefix(name)?
                    .strip_prefix('=')
                    .map(|value| value.trim_matches('"').to_owned())
            })
        })
    };
    let os = format!(
        "{}-{}",
        slug(field("ID").as_deref()),
        slug(field("VERSION_ID").as_deref())
    );
    let chip = std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|info| {
            info.lines()
                .find(|line| line.starts_with("model name"))
                .and_then(|line| line.split_once(':'))
                .map(|(_, value)| value.trim().to_owned())
        });
    (os, slug(chip.as_deref()))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn machine() -> (String, String) {
    (
        std::env::consts::OS.to_owned(),
        std::env::consts::ARCH.to_owned(),
    )
}

#[cfg(target_os = "macos")]
fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Lowercase, with every run of characters other than letters, digits, and `.` as one `-`.
fn slug(value: Option<&str>) -> String {
    let Some(value) = value else {
        return "unknown".to_owned();
    };
    let mut slug = String::new();
    for character in value.chars() {
        if character.is_ascii_alphanumeric() || character == '.' {
            slug.push(character.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.trim_end_matches('-').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screenshot_that_cannot_be_written_makes_its_frame_an_error()
    -> Result<(), Box<dyn std::error::Error>> {
        let out = tempfile::tempdir()?;
        let written = out.path().join("written.png");
        let (reported, to_write) = mpsc::sync_channel(2);
        for path in [written.clone(), out.path().join("missing/unwritten.png")] {
            let mut line = report::result("test.verify/1", "a/b", "light", "regular");
            line.status = Status::Pass;
            let image = RgbaImage::new(2, 2);
            reported.send(Reported {
                line,
                shot: Some(PendingShot { path, image }),
            })?;
        }
        drop(reported);
        let summary = thread::spawn(move || write_reported(&to_write))
            .join()
            .map_err(|_| "the writer panicked")?;
        assert_eq!(
            summary,
            Summary {
                passed: 1,
                failed: 0,
                errored: 1
            }
        );
        assert!(written.is_file());
        Ok(())
    }

    /// A window the display shrank (a 1024x768 CI runner) is one error naming the sizes, not a
    /// pass and not a list of viewport rule failures.
    #[test]
    fn a_window_smaller_than_asked_for_makes_its_frame_an_error() {
        let requested = gpui::size(gpui::px(1280.), gpui::px(800.));
        assert!(matches!(window_fits(requested, requested), Ok(())));

        let clamped = gpui::size(gpui::px(1024.), gpui::px(642.));
        let Err(error) = window_fits(requested, clamped) else {
            panic!("a window smaller than asked for fits");
        };
        assert!(
            matches!(error, FrameError::WindowClamped { requested: r, actual: a }
                if r == requested && a == clamped),
            "{error:?}"
        );

        let mut line = report::result("test.verify/1", "a/b", "light", "regular");
        fail(&mut line, &error);
        assert_eq!(line.status, Status::Error);
        assert_eq!(line.failures.len(), 1);
        assert_eq!(
            line.failures[0].actual,
            "display too small: asked for 1280x800, got 1024x642"
        );
    }

    #[test]
    fn fingerprint_parts_are_slugs() {
        assert_eq!(slug(Some("Apple M3 Max")), "apple-m3-max");
        assert_eq!(slug(Some("15.5")), "15.5");
        assert_eq!(slug(Some("  Intel(R) Core(TM) i9 ")), "intel-r-core-tm-i9");
        assert_eq!(slug(None), "unknown");
        let fingerprint = fingerprint(Some(2.0));
        assert_eq!(fingerprint.split('/').count(), 3, "{fingerprint}");
        assert!(fingerprint.ends_with("/2x"), "{fingerprint}");
    }
}
