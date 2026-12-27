use crate::app::{BombadilApp, Mounted};
use crate::error::DriverError;
use crate::native_events;
use gpui::{
    AnyWindowHandle, App, AppContext as _, BackgroundExecutor, Bounds, Pixels, Platform, Size,
    TestAppContext, TestDispatcher, VisualTestAppContext, VisualTestContext, Window, WindowBounds,
    WindowOptions, point, px,
};
use gpui_verify::driver::{Driver, WindowGone};
use gpui_verify::runner::composite_sheet_over_parent;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// How long a native window may take to reach its new size.
const RESIZE_TIMEOUT: Duration = Duration::from_secs(2);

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

    pub(crate) fn resize_root(&mut self, new_size: Size<Pixels>) -> Result<(), DriverError> {
        match self {
            Self::Headless { window, .. } => {
                window.simulate_resize(new_size);
                Ok(())
            }
            Self::Offscreen { .. } => self.resize_offscreen(new_size),
        }
    }

    /// Resizes the native window, as a person dragging its edge would, so everything bound to
    /// the window (its bounds observers, focus, sheets) carries on.
    fn resize_offscreen(&mut self, new_size: Size<Pixels>) -> Result<(), DriverError> {
        let root = self.root();
        self.update_in(root, |window, _| window.resize(new_size))?;
        let deadline = Instant::now() + RESIZE_TIMEOUT;
        loop {
            native_events::run_queued();
            self.run_until_parked();
            let size = self.update_in(root, |window, _| window.viewport_size())?;
            let reached = |now: Pixels, new: Pixels| f32::from(now - new).abs() <= 0.5;
            if reached(size.width, new_size.width) && reached(size.height, new_size.height) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(DriverError::Resize {
                    width: size.width.into(),
                    height: size.height.into(),
                });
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
