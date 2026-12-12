//! Execution backends for [`crate::session::Session`]: headless `TestAppContext` and offscreen
//! real-platform `VisualTestAppContext`.

use crate::app::{BombadilApp, Mounted};
use crate::error::DriverError;
use gpui::{
    AnyWindowHandle, App, AppContext as _, BackgroundExecutor, Bounds, Pixels, Platform, Size,
    TestAppContext, TestDispatcher, VisualTestAppContext, VisualTestContext, Window, WindowBounds,
    WindowOptions, point, px,
};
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

    pub(crate) fn update_app<T>(&mut self, update: impl FnOnce(&mut App) -> T) -> T {
        match self {
            Self::Headless { cx, .. } => cx.update(update),
            Self::Offscreen { cx, .. } => cx.update(update),
        }
    }

    pub(crate) fn update_in<T>(
        &mut self,
        window: AnyWindowHandle,
        update: impl FnOnce(&mut Window, &mut App) -> T,
    ) -> Result<T, DriverError> {
        match self {
            Self::Headless { cx, .. } => cx
                .update_window(window, |_, window, cx| update(window, cx))
                .map_err(DriverError::window_gone),
            Self::Offscreen { cx, .. } => cx
                .update_window(window, |_, window, cx| update(window, cx))
                .map_err(DriverError::window_gone),
        }
    }

    pub(crate) fn update_topmost<T>(
        &mut self,
        update: impl FnOnce(&mut Window, &mut App) -> T,
    ) -> Result<T, DriverError> {
        let root = self.root();
        let target = self.update_in(root, |_, cx| cx.topmost_sheet(root))?;
        self.update_in(target, update)
    }

    pub(crate) fn draw_all(&mut self) -> Result<(), DriverError> {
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
            Self::Offscreen { cx, root, .. } => {
                let old_root = *root;
                // Remove the previous window BEFORE opening the resized one so a responsive root
                // entity (like KitlingDesktop) is never rendered simultaneously at two different
                // viewport widths in one `flush_effects` cycle.
                let _ = cx.update_window(old_root, |_, window, _| window.remove_window());
                cx.run_until_parked();
                let mut mount_error: Option<DriverError> = None;
                let handle = cx
                    .open_offscreen_window(new_size, |window, cx| {
                        let Mounted { root, ready } = app.remount(window, cx);
                        if let Err(error) = ready {
                            mount_error = Some(DriverError::Mount(Box::new(error)));
                        }
                        root
                    })
                    .map_err(DriverError::open_window)?;
                let new_root: AnyWindowHandle = handle.into();
                *root = new_root;
                if let Some(error) = mount_error {
                    let _ = cx.update_window(new_root, |_, window, _| window.remove_window());
                    cx.run_until_parked();
                    return Err(error);
                }
                Ok(())
            }
        }
    }

    pub(crate) fn run_until_parked(&mut self) {
        match self {
            Self::Headless { cx, .. } => cx.run_until_parked(),
            Self::Offscreen { cx, .. } => cx.run_until_parked(),
        }
    }

    pub(crate) fn advance_clock(&mut self, by: Duration) {
        match self {
            Self::Headless { cx, .. } => cx.executor().advance_clock(by),
            Self::Offscreen { cx, .. } => cx.advance_clock(by),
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

    pub(crate) fn executor(&self) -> BackgroundExecutor {
        match self {
            Self::Headless { cx, .. } => cx.executor(),
            Self::Offscreen { cx, .. } => cx.executor(),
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
                .map_err(DriverError::window_gone)?;
            crate::screenshot::composite_sheet_over_parent(&mut image, &sheet_image, scale);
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
