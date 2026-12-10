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

struct Frame<'a, R, S, F> {
    scenario: &'a Scenario<R, S, F>,
    appearance: crate::scenario::Appearance,
    width: crate::scenario::WidthClass,
    shots: Shots,
    sandbox: &'a Sandbox,
    pristine: &'a Pristine,
    pending_shot: Cell<Option<PendingShot>>,
}

struct PendingShot {
    path: PathBuf,
    image: RgbaImage,
}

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

fn window_fits(requested: Size<Pixels>, actual: Size<Pixels>) -> Result<(), FrameError> {
    let differs = |asked: Pixels, got: Pixels| (asked.as_f32() - got.as_f32()).abs() >= 0.5;
    if differs(requested.width, actual.width) || differs(requested.height, actual.height) {
        Err(FrameError::WindowClamped { requested, actual })
    } else {
        Ok(())
    }
}

impl<R, S, F> Frame<'_, R, S, F> {
    fn name(&self) -> String {
        self.scenario.id.frame_name(self.appearance, self.width)
    }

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
        let mut image = cx.capture_screenshot(window)?;
        let mut current = window;
        while let Some(sheet) = cx.update(|cx| cx.attached_sheet(current)) {
            let sheet_image = cx.capture_screenshot(sheet)?;
            let scale = cx
                .update_window(sheet, |_, window, _| window.scale_factor())
                .unwrap_or(1.0);
            composite_sheet_over_parent(&mut image, &sheet_image, scale);
            current = sheet;
        }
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

/// Composites an offscreen native sheet capture centered over its dimmed parent window so
/// verification screenshots show both the parent context and the floating macOS sheet.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::suboptimal_flops,
    clippy::too_many_lines
)] // Pixel-level SDF and Porter-Duff compositing over bounded screenshot dimensions.
fn composite_sheet_over_parent(parent: &mut RgbaImage, sheet: &RgbaImage, scale: f32) {
    let (pw, ph) = (parent.width() as i32, parent.height() as i32);
    let (sw, sh) = (sheet.width() as i32, sheet.height() as i32);
    if pw == 0 || ph == 0 || sw == 0 || sh == 0 {
        return;
    }

    // Soft macOS parent dimming (~25%).
    for pixel in parent.pixels_mut() {
        pixel[0] = (f32::from(pixel[0]) * 0.75).round() as u8;
        pixel[1] = (f32::from(pixel[1]) * 0.75).round() as u8;
        pixel[2] = (f32::from(pixel[2]) * 0.75).round() as u8;
    }

    let ox = (pw - sw) / 2;
    let oy = (ph - sh) / 2;
    let half_w = sw as f32 * 0.5;
    let half_h = sh as f32 * 0.5;
    let radius = (20.0 * scale.max(1.0)).min(half_w).min(half_h);
    let cx = ox as f32 + half_w;
    let cy = oy as f32 + half_h;

    let rounded_rect_sdf = |px: f32, py: f32, center_x: f32, center_y: f32| -> f32 {
        let qx = (px - center_x).abs() - (half_w - radius);
        let qy = (py - center_y).abs() - (half_h - radius);
        qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius
    };

    // Elevation shadow matching native macOS dark/light sheets.
    let shadow_offset_y = 14.0 * scale.max(1.0);
    let shadow_blur = 28.0 * scale.max(1.0);
    let shadow_pad = (shadow_blur * 1.5).ceil() as i32;
    let sx0 = (ox - shadow_pad).max(0);
    let sy0 = (oy - shadow_pad).max(0);
    let sx1 = (ox + sw + shadow_pad).min(pw);
    let sy1 = (oy + sh + shadow_pad + shadow_offset_y.ceil() as i32).min(ph);
    for y in sy0..sy1 {
        for x in sx0..sx1 {
            let sdf = rounded_rect_sdf(x as f32 + 0.5, y as f32 + 0.5, cx, cy + shadow_offset_y);
            if sdf < shadow_blur * 1.5 {
                let d = sdf.max(0.0);
                let t = (1.0 - d / (shadow_blur * 1.5)).clamp(0.0, 1.0);
                let alpha = 0.42 * t * t;
                let out = parent.get_pixel_mut(x as u32, y as u32);
                let inv = 1.0 - alpha;
                out[0] = (f32::from(out[0]) * inv).round() as u8;
                out[1] = (f32::from(out[1]) * inv).round() as u8;
                out[2] = (f32::from(out[2]) * inv).round() as u8;
            }
        }
    }

    // Blit rounded sheet with anti-aliased corner coverage and subtle 1 px rim.
    let x0 = ox.max(0);
    let y0 = oy.max(0);
    let x1 = (ox + sw).min(pw);
    let y1 = (oy + sh).min(ph);
    for y in y0..y1 {
        for x in x0..x1 {
            let sdf = rounded_rect_sdf(x as f32 + 0.5, y as f32 + 0.5, cx, cy);
            let coverage = (0.5 - sdf).clamp(0.0, 1.0);
            if coverage <= 0.0 {
                continue;
            }
            let src = sheet.get_pixel((x - ox) as u32, (y - oy) as u32);
            let src_a = f32::from(src[3]) / 255.0;
            let eff_a = src_a * coverage;
            let out = parent.get_pixel_mut(x as u32, y as u32);
            let inv = 1.0 - eff_a;
            // Metal captures carry premultiplied RGBA; blend with rounded-rect coverage.
            let mut r = f32::from(src[0]) * coverage + f32::from(out[0]) * inv;
            let mut g = f32::from(src[1]) * coverage + f32::from(out[1]) * inv;
            let mut b = f32::from(src[2]) * coverage + f32::from(out[2]) * inv;
            // Subtle specular hairline rim inside the sheet edge.
            if sdf > -1.2 * scale.max(1.0) && sdf <= 0.0 {
                let rim = 0.14 * coverage;
                r = r * (1.0 - rim) + 255.0 * rim;
                g = g * (1.0 - rim) + 255.0 * rim;
                b = b * (1.0 - rim) + 255.0 * rim;
            }
            out[0] = r.round().clamp(0.0, 255.0) as u8;
            out[1] = g.round().clamp(0.0, 255.0) as u8;
            out[2] = b.round().clamp(0.0, 255.0) as u8;
            out[3] = 255;
        }
    }
}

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

    #[test]
    fn compositing_sheet_dims_parent_and_centers_sheet() {
        let mut parent = RgbaImage::from_pixel(120, 120, image::Rgba([200, 200, 200, 255]));
        let sheet = RgbaImage::from_pixel(40, 40, image::Rgba([40, 80, 120, 255]));
        composite_sheet_over_parent(&mut parent, &sheet, 1.0);
        // Corner far from the sheet is dimmed to ~75%.
        assert_eq!(parent.get_pixel(0, 0)[0], 150);
        // Center inside the sheet carries the sheet's exact color.
        assert_eq!(*parent.get_pixel(60, 60), image::Rgba([40, 80, 120, 255]));
        // Immediately beneath the sheet's bottom edge (y = 80), the drop shadow is continuous
        // (no bright gap between the sheet edge and the offset shadow).
        assert!(
            parent.get_pixel(60, 81)[0] < 100,
            "expected shadow beneath sheet edge, got {:?}",
            parent.get_pixel(60, 81)
        );
        // Premultiplied translucent sheet pixels composite without double-darkening.
        let mut translucent_parent =
            RgbaImage::from_pixel(120, 120, image::Rgba([200, 200, 200, 255]));
        let translucent_sheet = RgbaImage::from_pixel(40, 40, image::Rgba([240, 240, 240, 240]));
        composite_sheet_over_parent(&mut translucent_parent, &translucent_sheet, 1.0);
        assert!(
            translucent_parent.get_pixel(60, 60)[0] >= 245,
            "expected premultiplied light sheet near 249, got {:?}",
            translucent_parent.get_pixel(60, 60)
        );
        // Larger-than-parent sheet clips cleanly without panicking.
        let huge = RgbaImage::from_pixel(160, 160, image::Rgba([10, 20, 30, 255]));
        composite_sheet_over_parent(&mut parent, &huge, 1.0);
        assert_eq!(*parent.get_pixel(60, 60), image::Rgba([10, 20, 30, 255]));
    }
}
