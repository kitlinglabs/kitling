//! Stateful interactive GPUI session shared by the Bombadil JSONL driver and interactive CLIs.

use crate::action::{Action, StepMode};
use crate::app::{ActionOutcome, BombadilApp};
use crate::backend::{Backend, LiveBackend, ScreenshotMode};
use crate::dispatch;
use crate::error::DriverError;
use crate::observe::{self, Observation};
use crate::screenshot;
use crate::settle;
use gpui::{px, size};
use gpui_verify::driver::{Driver as _, MAX_SETTLE_ROUNDS, queued_tasks};
use image::RgbaImage;
use std::time::Duration;

/// Output of one [`Session::observe`] or [`Session::step`] call.
#[derive(Clone, Debug)]
pub struct StepOutput {
    pub observation: Observation,
    pub outcome: ActionOutcome,
    /// Raw PNG bytes when [`ScreenshotMode::EveryState`] is enabled on an offscreen backend.
    pub screenshot_png: Option<Vec<u8>>,
}

/// A live, mounted GPUI application driven step by step.
pub struct Session<A: BombadilApp> {
    app: A,
    backend: LiveBackend,
    closed: bool,
    /// A failed resize lost the root window ([`DriverError::RootLost`]): every later call fails
    /// with [`DriverError::SessionLost`].
    lost: bool,
}

impl<A: BombadilApp> Session<A> {
    /// Prepares `app`, opens its root window on `backend`, and performs an initial settle.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError`] if app preparation, mounting, window creation, or initial settling
    /// fails.
    pub fn open(mut app: A, backend: Backend) -> Result<Self, DriverError> {
        let mut live = LiveBackend::open(&mut app, backend)?;
        let _ = settle::step(&mut live, StepMode::default())?;
        Ok(Self {
            app,
            backend: live,
            closed: false,
            lost: false,
        })
    }

    /// Driver name reported in handshakes.
    #[must_use]
    pub fn name(&self) -> &str {
        self.app.name()
    }

    /// Read-only access to the app instance.
    #[must_use]
    pub const fn app(&self) -> &A {
        &self.app
    }

    /// Whether [`Self::capture_rgba`] returns screenshots: on an offscreen backend only.
    #[must_use]
    pub const fn can_capture(&self) -> bool {
        self.backend.is_offscreen()
    }

    /// Whether the session lost its root window, so it drives nothing more and its owner should
    /// close it.
    #[must_use]
    pub const fn is_lost(&self) -> bool {
        self.lost
    }

    const fn live(&self) -> Result<(), DriverError> {
        if self.lost {
            return Err(DriverError::SessionLost);
        }
        Ok(())
    }

    /// Captures the current settled observation (and PNG bytes when [`ScreenshotMode::EveryState`]).
    ///
    /// # Errors
    ///
    /// Returns [`DriverError`] if the window closed or screenshot capture failed.
    pub fn observe(&mut self) -> Result<StepOutput, DriverError> {
        self.live()?;
        let settled = queued_tasks(&self.backend.executor()) == 0;
        self.capture_output(ActionOutcome::Applied, settled)
    }

    /// Dispatches `action`, advances GPUI according to `action.step_mode()`, and returns the
    /// resulting observation. An action with a number above its maximum
    /// ([`Action::exceeded_limit`]) is not applied and advances nothing.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError`] if the window closed or screenshot capture failed, and
    /// [`DriverError::RootLost`] when a resize lost the root window: the session is then lost
    /// ([`Self::is_lost`]) and every later call returns [`DriverError::SessionLost`].
    pub fn step(&mut self, action: Action<A::CustomAction>) -> Result<StepOutput, DriverError> {
        self.live()?;
        if let Some(reason) = action.exceeded_limit() {
            let settled = queued_tasks(&self.backend.executor()) == 0;
            return self.capture_output(ActionOutcome::NotApplied(reason), settled);
        }
        let step_mode = action.step_mode();
        let (outcome, settled) = match action {
            Action::AdvanceClock { ms } => (
                ActionOutcome::Applied,
                gpui_verify::driver::advance_within(
                    &mut self.backend,
                    Duration::from_millis(ms),
                    MAX_SETTLE_ROUNDS,
                )?,
            ),
            other => {
                let outcome = self.dispatch_action(other)?;
                let settled = settle::step(&mut self.backend, step_mode)?;
                (outcome, settled)
            }
        };
        self.capture_output(outcome, settled)
    }

    fn dispatch_action(
        &mut self,
        action: Action<A::CustomAction>,
    ) -> Result<ActionOutcome, DriverError> {
        match action {
            Action::ClickElement { path, kind, .. } => {
                Ok(self.backend.update_window(|window, cx| {
                    match dispatch::find_by_path(window, &path) {
                        Ok(node) => {
                            dispatch::click_at(node.center(), kind, window, cx);
                            ActionOutcome::Applied
                        }
                        Err(reason) => ActionOutcome::NotApplied(reason),
                    }
                })?)
            }
            Action::ClickTarget { target, kind, .. } => {
                Ok(self.backend.update_window(|window, cx| {
                    match dispatch::find_by_target(window, &target) {
                        Ok(node) => {
                            dispatch::click_at(node.center(), kind, window, cx);
                            ActionOutcome::Applied
                        }
                        Err(reason) => ActionOutcome::NotApplied(reason),
                    }
                })?)
            }
            Action::ClickPoint { x, y, kind, .. } => {
                Ok(self.backend.update_window(|window, cx| {
                    match dispatch::checked_point(window, x, y) {
                        Ok(pos) => {
                            dispatch::click_at(pos, kind, window, cx);
                            ActionOutcome::Applied
                        }
                        Err(reason) => ActionOutcome::NotApplied(reason),
                    }
                })?)
            }
            Action::HoverElement { path, .. } => Ok(self.backend.update_window(|window, cx| {
                match dispatch::find_by_path(window, &path) {
                    Ok(node) => {
                        dispatch::hover_at(node.center(), window, cx);
                        ActionOutcome::Applied
                    }
                    Err(reason) => ActionOutcome::NotApplied(reason),
                }
            })?),
            Action::HoverPoint { x, y, .. } => Ok(self.backend.update_window(|window, cx| {
                match dispatch::checked_point(window, x, y) {
                    Ok(pos) => {
                        dispatch::hover_at(pos, window, cx);
                        ActionOutcome::Applied
                    }
                    Err(reason) => ActionOutcome::NotApplied(reason),
                }
            })?),
            Action::TypeText { text, .. } => {
                self.backend.update_window(|window, cx| {
                    dispatch::type_text(&text, window, cx);
                })?;
                Ok(ActionOutcome::Applied)
            }
            Action::Key { chord, .. } => Ok(self
                .backend
                .update_window(|window, cx| dispatch::press_chord(&chord, window, cx))?),
            Action::Scroll { x, y, dx, dy, .. } => Ok(self
                .backend
                .update_window(|window, cx| dispatch::scroll_at(x, y, dx, dy, window, cx))?),
            Action::Resize { width, height, .. } => self.resize(width, height),
            Action::CompleteSheetDismissals => {
                if self.backend.complete_sheet_dismissals() {
                    Ok(ActionOutcome::Applied)
                } else {
                    Ok(ActionOutcome::NotApplied(
                        "sheet dismissal deferral is only supported on headless backend".to_owned(),
                    ))
                }
            }
            Action::Custom { action, .. } => {
                let app = &mut self.app;
                Ok(self
                    .backend
                    .update_window(|window, cx| app.apply_custom(action, window, cx))?)
            }
            Action::AdvanceClock { .. } => Ok(ActionOutcome::Applied),
        }
    }

    /// Resizes the root window. A failed resize whose window still stands at its previous size
    /// is not applied; one that lost the root window loses the session.
    fn resize(&mut self, width: f32, height: f32) -> Result<ActionOutcome, DriverError> {
        if !width.is_finite() || !height.is_finite() || width < 100.0 || height < 100.0 {
            return Ok(ActionOutcome::NotApplied(format!(
                "invalid window size ({width}x{height})"
            )));
        }
        match self
            .backend
            .resize_root(&mut self.app, size(px(width), px(height)))
        {
            Ok(()) => Ok(ActionOutcome::Applied),
            Err(error @ DriverError::RootLost { .. }) => {
                self.lost = true;
                Err(error)
            }
            Err(error) => Ok(ActionOutcome::NotApplied(format!(
                "resizing failed and the window kept its size: {error}"
            ))),
        }
    }

    /// Captures a raw RGBA screenshot of the current offscreen window (including any attached
    /// native sheets). Returns `Ok(None)` on headless backends.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError`] if redraw or Metal capture fails.
    pub fn capture_rgba(&mut self) -> Result<Option<RgbaImage>, DriverError> {
        self.live()?;
        self.backend.draw_all()?;
        self.backend.capture_offscreen()
    }

    /// Captures a PNG screenshot on demand. Returns `Ok(None)` on headless backends.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError`] if capture or PNG encoding fails.
    pub fn capture_png(&mut self) -> Result<Option<Vec<u8>>, DriverError> {
        self.capture_rgba()?
            .map(|img| screenshot::encode_png(&img))
            .transpose()
    }

    /// Logical display scale factor of the root window (`1.0` headless, typically `2.0` Retina).
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::WindowGone`] if the root window is closed.
    pub fn scale_factor(&mut self) -> Result<f32, DriverError> {
        self.live()?;
        let root = self.backend.root();
        Ok(self
            .backend
            .update_in(root, |window, _| window.scale_factor())?)
    }

    /// Current logical viewport size `[width, height]` of the root window.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::WindowGone`] if the root window is closed.
    pub fn root_viewport(&mut self) -> Result<[f32; 2], DriverError> {
        self.live()?;
        let root = self.backend.root();
        Ok(self.backend.update_in(root, |window, _| {
            let size = window.viewport_size();
            [f32::from(size.width), f32::from(size.height)]
        })?)
    }

    /// Cleanly unmounts the app and closes its root window.
    pub fn close(mut self) {
        self.close_inner();
    }

    fn close_inner(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        let app = &mut self.app;
        self.backend.update_app(|cx| app.unmount(cx));
        self.backend.close();
    }

    fn capture_output(
        &mut self,
        outcome: ActionOutcome,
        settled: bool,
    ) -> Result<StepOutput, DriverError> {
        let root = self.backend.root();
        let (target, active_window, sheet_depth) = self
            .backend
            .update_in(root, |_, cx| observe::sheet_info(root, cx))?;
        let app = &self.app;
        let observation = self.backend.update_in(target, |window, cx| {
            let extra = app.observe_extra(window, cx);
            observe::read_window(window, active_window, sheet_depth, settled, extra)
        })?;
        let screenshot_png = match self.backend.screenshot_mode() {
            ScreenshotMode::EveryState => self.capture_png()?,
            ScreenshotMode::Disabled | ScreenshotMode::OnDemand => None,
        };
        Ok(StepOutput {
            observation,
            outcome,
            screenshot_png,
        })
    }
}

impl<A: BombadilApp> Drop for Session<A> {
    fn drop(&mut self) {
        self.close_inner();
    }
}
