//! How an app plugs into verification: [`VerifyApp`] says what to prepare once, how to mount
//! one frame, and what the sandbox must keep out.

use crate::frame::FrameNode;
use crate::sandbox::SandboxPolicy;
use crate::scenario::{Appearance, Fault, InvalidScenarioId, Route, Scenario, Seed, WidthClass};
use gpui::{App, AssetSource, Entity, Pixels, Render, Size, Window};
use std::path::Path;
use std::sync::Arc;

/// A scenario of app `A`.
pub type AppScenario<A> =
    Scenario<<A as VerifyApp>::Route, <A as VerifyApp>::Seed, <A as VerifyApp>::Fault>;

/// An error from an app's hook, reported as the frame's (or the run's) error.
pub type HookError = Box<dyn std::error::Error + Send + Sync>;

/// What the runner names itself and its output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunnerIdentity {
    /// How the runner is invoked, for messages and usage: `my-app verify`.
    pub program: &'static str,
    /// The schema every output line carries, such as `my-app.verify/1`.
    pub schema: &'static str,
}

/// One frame to mount: a scenario in one appearance at one width.
#[derive(Debug)]
pub struct FrameSpec<'a, R, S, F = crate::scenario::NoFault> {
    pub scenario: &'a Scenario<R, S, F>,
    pub appearance: Appearance,
    pub width: WidthClass,
    /// This frame's own copy of the data folder (`--data-dir`), so what one frame writes never
    /// reaches the next. The template itself is never opened.
    pub data_dir: &'a Path,
}

/// A mounted frame: the window's root, what the app needs to unmount it, and whether seeding
/// succeeded. The root is returned even when seeding fails, since the window must have one.
#[derive(Debug)]
pub struct Mounted<V, M> {
    pub root: Entity<V>,
    pub state: M,
    pub seeded: Result<(), HookError>,
}

/// An app that can be verified.
///
/// Implement it once, beside the app's scenario registry, and call [`crate::runner::main`] from the app's `main` (the platform must be created on the main
/// thread) and [`crate::semantic::run_scenario`] from its tests.
pub trait VerifyApp {
    /// The routes a scenario can open on.
    type Route: Route;
    /// The states a frame can start from.
    type Seed: Seed;
    /// What a scenario can make go wrong while a frame runs, applied by [`Self::mount`];
    /// [`crate::scenario::NoFault`] for an app that injects none.
    type Fault: Fault;
    /// The window root's view.
    type Root: Render + 'static;
    /// What [`Self::unmount`] needs, such as the app's shell entity.
    type State;

    /// The runner's name and output schema.
    fn identity() -> RunnerIdentity;

    /// The variables and marker the sandbox guard checks before anything runs.
    fn sandbox_policy() -> SandboxPolicy;

    /// The app's assets (icons, fonts), as the app's own window would load them.
    fn assets() -> Arc<dyn AssetSource>;

    /// Every registered scenario.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidScenarioId`] when a route registers a malformed state name.
    fn scenarios() -> Result<Vec<AppScenario<Self>>, InvalidScenarioId>;

    /// One-time app setup, before any window: themes, key bindings, and every seam that keeps
    /// the app inside the sandbox (credentials in memory, no network, no other program run).
    /// `home` is the sandbox's `HOME`.
    ///
    /// # Errors
    ///
    /// Fails when the app cannot be set up; the run stops.
    fn prepare(home: &Path, cx: &mut App) -> Result<(), HookError>;

    /// Runs before the frame's window opens, such as saving the forced appearance as the app's
    /// preference. Rejecting the frame here (an unknown seed) reports it as an error.
    ///
    /// # Errors
    ///
    /// Fails when the frame cannot be mounted.
    fn before_window(
        frame: &FrameSpec<'_, Self::Route, Self::Seed, Self::Fault>,
        cx: &mut App,
    ) -> Result<(), HookError> {
        let _ = (frame, cx);
        Ok(())
    }

    /// Builds the window's root for `frame`, as the app composes its main window.
    fn mount(
        frame: &FrameSpec<'_, Self::Route, Self::Seed, Self::Fault>,
        window: &mut Window,
        cx: &mut App,
    ) -> Mounted<Self::Root, Self::State>;

    /// Releases what the frame holds before its window closes, so the next frame (which opens a
    /// fresh copy of the same data) is not refused.
    fn unmount(state: Self::State, cx: &mut App) {
        let _ = (state, cx);
    }

    /// The window's content size for `width`.
    #[must_use]
    fn window_size(width: WidthClass) -> Size<Pixels> {
        width.default_size()
    }

    /// Whether `node` is one of the app's empty states ("nothing here yet"), for the frame rule
    /// that an alert and an empty state never show together
    /// ([`crate::frame::contradiction_failures`]). The default marks none, which turns the rule
    /// off.
    #[must_use]
    fn is_empty_state(node: &FrameNode) -> bool {
        let _ = node;
        false
    }
}
