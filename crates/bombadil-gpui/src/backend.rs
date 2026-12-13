//! Execution backends for [`crate::session::Session`]: headless `TestAppContext` and offscreen
//! real-platform `VisualTestAppContext`, both driven as `gpui-verify`'s [`Driver`].

use crate::app::{BombadilApp, Mounted};
use crate::error::DriverError;
use gpui::{
    AnyWindowHandle, App, AppContext as _, BackgroundExecutor, Bounds, Pixels, Platform, Size,
    TestAppContext, TestDispatcher, VisualTestAppContext, VisualTestContext, Window, WindowBounds,
    WindowOptions, point, px,
};
use gpui_verify::driver::{Driver, WindowGone};
use gpui_verify::runner::composite_sheet_over_parent;
use std::rc::Rc;
use std::time::Duration;

/// How headless sheet dismissals behave.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum SheetDismissal {
    /// Sheets close immediately on `remove_window`.
    #[default]
    Immediate,
    /// Sheets dismiss asynchronously like macOS `endSheet:` until completed.
    Deferred,
}

/// Whether offscreen screenshots are captured automatically, on demand, or disabled.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum ScreenshotMode {
    #[default]
    Disabled,
    /// Capture a PNG on every observed state (for Bombadil replay with `--screenshots`).
    EveryState,
    /// Only capture when explicitly requested (e.g. interactive agent `screenshot` command).
    OnDemand,
}

/// Execution backend chosen when opening a [`crate::session::Session`].
#[non_exhaustive]
pub enum Backend {
    /// Headless `TestAppContext`: no GPU, no display server, parallel-safe, deterministic clock.
    Headless {
        dispatcher_seed: u64,
        sheet_dismissal: SheetDismissal,
    },
    /// Real platform offscreen window (`VisualTestAppContext`): must run on the main thread,
    /// supports real Metal/GPU screenshots with native sheet compositing.
    Offscreen {
        platform: Rc<dyn Platform>,
        screenshots: ScreenshotMode,
    },
}

impl Backend {
    /// Default deterministic headless backend with immediate sheet dismissal.
    #[must_use]
    pub const fn headless(dispatcher_seed: u64) -> Self {
        Self::Headless {
            dispatcher_seed,
            sheet_dismissal: SheetDismissal::Immediate,
        }
    }

    /// Returns the configured [`ScreenshotMode`] (`Disabled` for headless).
    #[must_use]
    pub const fn screenshot_mode(&self) -> ScreenshotMode {
        match self {
            Self::Headless { .. } => ScreenshotMode::Disabled,
            Self::Offscreen { screenshots, .. } => *screenshots,
        }
    }
}

pub(crate) enum LiveBackend {
    Headless {
        cx: TestAppContext,
        window: VisualTestContext,
    },
    Offscreen {
        cx: VisualTestAppContext,
        root: AnyWindowHandle,
        screenshots: ScreenshotMode,
    },
}

impl LiveBackend {
    pub(crate) fn open<A: BombadilApp>(app: &mut A, backend: Backend) -> Result<Self, DriverError> {
        let assets = app.assets();
        let initial_size = app.initial_size();
        match backend {
            Backend::Headless {
                dispatcher_seed,
                sheet_dismissal,
            } => {
                let mut cx = TestAppContext::build(TestDispatcher::new(dispatcher_seed), None);
                if sheet_dismissal == SheetDismissal::Deferred {
                    cx.defer_sheet_dismissals();
                }
                cx.update(|cx| {
                    app.prepare(cx)
                        .map_err(|error| DriverError::Prepare(Box::new(error)))
                })?;
                let mut mount_error: Option<DriverError> = None;
                let handle = cx
                    .update(|cx| {
                        cx.open_window(
                            WindowOptions {
                                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                                    point(px(0.), px(0.)),
                                    initial_size,
                                ))),
                                ..WindowOptions::default()
                            },
                            |window, cx| {
                                let Mounted { root, ready } = app.mount(window, cx);
                                if let Err(error) = ready {
                                    mount_error = Some(DriverError::Mount(Box::new(error)));
                                }
                                root
                            },
                        )
                    })
                    .map_err(DriverError::open_window)?;
                if let Some(error) = mount_error {
                    let _ = cx.update_window(handle.into(), |_, window, _| window.remove_window());
                    cx.run_until_parked();
                    return Err(error);
                }
                let window = VisualTestContext::from_window(handle.into(), &cx);
                Ok(Self::Headless { cx, window })
            }
            Backend::Offscreen {
                platform,
                screenshots,
            } => {
                let mut cx = VisualTestAppContext::with_asset_source(platform, assets);
                cx.update(|cx| {
                    app.prepare(cx)
                        .map_err(|error| DriverError::Prepare(Box::new(error)))
                })?;
                let mut mount_error: Option<DriverError> = None;
                let handle = cx
                    .open_offscreen_window(initial_size, |window, cx| {
                        let Mounted { root, ready } = app.mount(window, cx);
                        if let Err(error) = ready {
                            mount_error = Some(DriverError::Mount(Box::new(error)));
                        }
                        root
                    })
                    .map_err(DriverError::open_window)?;
                let root: AnyWindowHandle = handle.into();
                if let Some(error) = mount_error {
                    let _ = cx.update_window(root, |_, window, _| window.remove_window());
                    cx.run_until_parked();
                    return Err(error);
                }
                Ok(Self::Offscreen {
                    cx,
                    root,
                    screenshots,
                })
            }
        }
    }

    pub(crate) fn root(&self) -> AnyWindowHandle {
        match self {
            Self::Headless { window, .. } => gpui::VisualContext::window_handle(window),
            Self::Offscreen { root, .. } => *root,
        }
    }

    pub(crate) const fn screenshot_mode(&self) -> ScreenshotMode {
        match self {
            Self::Headless { .. } => ScreenshotMode::Disabled,
            Self::Offscreen { screenshots, .. } => *screenshots,
        }
    }

    pub(crate) const fn is_offscreen(&self) -> bool {
        matches!(self, Self::Offscreen { .. })
    }

    pub(crate) fn update_app<T>(&mut self, update: impl FnOnce(&mut App) -> T) -> T {
        match self {
            Self::Headless { cx, .. } => cx.update(update),
            Self::Offscreen { cx, .. } => cx.update(update),
        }
    }

    pub(crate) fn resize_root<A: BombadilApp>(
        &mut self,
        app: &mut A,
        new_size: Size<Pixels>,
    ) -> Result<(), DriverError> {
        match self {
            Self::Headless { window, .. } => {
                window.simulate_resize(new_size);
                Ok(())
            }
            // An offscreen window can't be resized: the app moves to a new one of the new size.
            Self::Offscreen { cx, root, .. } => {
                let old_size = cx
                    .update_window(*root, |_, window, _| window.viewport_size())
                    .map_err(|error| WindowGone::new(&error))?;
                replace_root(
                    cx,
                    root,
                    [new_size, old_size],
                    |cx, size| {
                        let mut mount_error: Option<DriverError> = None;
                        let handle = cx
                            .open_offscreen_window(size, |window, cx| {
                                let Mounted { root, ready } = app.remount(window, cx);
                                if let Err(error) = ready {
                                    mount_error = Some(DriverError::Mount(Box::new(error)));
                                }
                                root
                            })
                            .map_err(DriverError::open_window)?;
                        let opened: AnyWindowHandle = handle.into();
                        if let Some(error) = mount_error {
                            let _ = cx.update_window(opened, |_, window, _| window.remove_window());
                            cx.run_until_parked();
                            return Err(error);
                        }
                        Ok(opened)
                    },
                    |cx, old| {
                        let _ = cx.update_window(old, |_, window, _| window.remove_window());
                        cx.run_until_parked();
                    },
                )
            }
        }
    }

    pub(crate) fn complete_sheet_dismissals(&mut self) -> bool {
        match self {
            Self::Headless { cx, .. } => {
                cx.complete_sheet_dismissals();
                true
            }
            Self::Offscreen { .. } => false,
        }
    }

    pub(crate) fn capture_offscreen(&mut self) -> Result<Option<image::RgbaImage>, DriverError> {
        let Self::Offscreen { cx, root, .. } = self else {
            return Ok(None);
        };
        let root = *root;
        let mut image = cx
            .capture_screenshot(root)
            .map_err(DriverError::screenshot)?;
        let sheets: Vec<_> = cx.update(|cx| cx.sheets_above(root).collect());
        for sheet in sheets {
            let sheet_image = cx
                .capture_screenshot(sheet)
                .map_err(DriverError::screenshot)?;
            let scale = cx
                .update_window(sheet, |_, window, _| window.scale_factor())
                .map_err(|error| WindowGone::new(&error))?;
            composite_sheet_over_parent(&mut image, &sheet_image, scale);
        }
        Ok(Some(image))
    }

    pub(crate) fn close(&mut self) {
        let root = self.root();
        let _ = self.update_in(root, |window, _| window.remove_window());
        self.run_until_parked();
        match self {
            Self::Headless { cx, .. } => {
                cx.quit();
                cx.run_until_parked();
            }
            Self::Offscreen { cx, .. } => {
                cx.update(App::shutdown);
                cx.run_until_parked();
            }
        }
    }
}

impl Driver for LiveBackend {
    fn root(&self) -> AnyWindowHandle {
        match self {
            Self::Headless { window, .. } => gpui::VisualContext::window_handle(window),
            Self::Offscreen { root, .. } => *root,
        }
    }

    fn update_in<T>(
        &mut self,
        window: AnyWindowHandle,
        update: impl FnOnce(&mut Window, &mut App) -> T,
    ) -> Result<T, WindowGone> {
        match self {
            Self::Headless { cx, .. } => {
                cx.update_window(window, |_, window, cx| update(window, cx))
            }
            Self::Offscreen { cx, .. } => {
                cx.update_window(window, |_, window, cx| update(window, cx))
            }
        }
        .map_err(|error| WindowGone::new(&error))
    }

    fn run_until_parked(&mut self) {
        match self {
            Self::Headless { cx, .. } => cx.run_until_parked(),
            Self::Offscreen { cx, .. } => cx.run_until_parked(),
        }
    }

    fn advance_clock(&mut self, by: Duration) {
        match self {
            Self::Headless { cx, .. } => cx.executor().advance_clock(by),
            Self::Offscreen { cx, .. } => cx.advance_clock(by),
        }
    }

    fn executor(&self) -> BackgroundExecutor {
        match self {
            Self::Headless { cx, .. } => cx.executor(),
            Self::Offscreen { cx, .. } => cx.executor(),
        }
    }
}

/// Moves the root to a new window of size `new`, `[new, old]`: `remove` closes the window `root`
/// names first, so the app (whose root entity the new window reuses) never renders in two
/// windows at two sizes at once; then `open` makes the new one. When that fails, `open` makes
/// one at the `old` size instead, which becomes the root, usable, and the resize's error is
/// returned. When that fails too, nothing is left to drive: [`DriverError::RootLost`].
fn replace_root<C, W: Copy, S: Copy>(
    cx: &mut C,
    root: &mut W,
    [new, old]: [S; 2],
    mut open: impl FnMut(&mut C, S) -> Result<W, DriverError>,
    remove: impl FnOnce(&mut C, W),
) -> Result<(), DriverError> {
    remove(cx, *root);
    let resize = match open(cx, new) {
        Ok(opened) => {
            *root = opened;
            return Ok(());
        }
        Err(error) => error,
    };
    match open(cx, old) {
        Ok(reopened) => {
            *root = reopened;
            Err(resize)
        }
        Err(reopen) => Err(DriverError::RootLost {
            resize: Box::new(resize),
            reopen: Box::new(reopen),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows as `replace_root` sees them: what happened, in order, and the next window's id.
    #[derive(Default)]
    struct Windows {
        log: Vec<String>,
        next: u32,
    }

    impl Windows {
        /// Opens a window of `width`, unless `width` is one of `failing`.
        fn open(&mut self, width: u32, failing: &[u32]) -> Result<u32, DriverError> {
            if failing.contains(&width) {
                self.log.push(format!("open {width} failed"));
                return Err(DriverError::OpenWindow(format!("no window of {width}")));
            }
            self.next += 1;
            self.log.push(format!("open {} at {width}", self.next));
            Ok(self.next)
        }
    }

    /// Resizes root window 0 from 1280 to 720 with the widths in `failing` failing to open.
    fn resize(failing: &[u32]) -> (Result<(), DriverError>, u32, Vec<String>) {
        let mut windows = Windows::default();
        let mut root = 0;
        let result = replace_root(
            &mut windows,
            &mut root,
            [720, 1280],
            |windows, width| windows.open(width, failing),
            |windows, old| windows.log.push(format!("remove {old}")),
        );
        (result, root, windows.log)
    }

    #[test]
    fn a_resize_removes_the_old_root_before_opening_the_new() {
        let (result, root, log) = resize(&[]);
        assert!(matches!(result, Ok(())), "{result:?}");
        assert_eq!(root, 1);
        assert_eq!(log, ["remove 0", "open 1 at 720"]);
    }

    #[test]
    fn a_failed_resize_leaves_a_usable_root_at_the_old_size() {
        let (result, root, log) = resize(&[720]);
        assert!(
            matches!(&result, Err(DriverError::OpenWindow(reason)) if reason == "no window of 720"),
            "{result:?}"
        );
        assert_eq!(root, 1);
        assert_eq!(log, ["remove 0", "open 720 failed", "open 1 at 1280"]);
    }

    #[test]
    fn a_resize_that_cannot_reopen_the_old_size_loses_the_root() {
        let (result, _, log) = resize(&[720, 1280]);
        assert!(
            matches!(
                &result,
                Err(DriverError::RootLost { resize, reopen })
                    if matches!(**resize, DriverError::OpenWindow(_))
                        && matches!(**reopen, DriverError::OpenWindow(_))
            ),
            "{result:?}"
        );
        assert_eq!(log, ["remove 0", "open 720 failed", "open 1280 failed"]);
    }
}
