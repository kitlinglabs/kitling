//! How an app plugs into verification: [`VerifyApp`] says what to prepare once, how to mount
//! one frame, and what the sandbox must keep out.

use crate::frame::FrameNode;
use crate::sandbox::SandboxPolicy;
use crate::scenario::{Appearance, Fault, InvalidScenarioId, Route, Scenario, Seed, WidthClass};
use gpui::{App, AssetSource, Entity, Pixels, Render, Size, Window};
use std::path::Path;
use std::sync::Arc;

pub type AppScenario<A> =
    Scenario<<A as VerifyApp>::Route, <A as VerifyApp>::Seed, <A as VerifyApp>::Fault>;

pub type HookError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunnerIdentity {
    pub program: &'static str,
    /// The schema every output line carries, such as `my-app.verify/1`.
    pub schema: &'static str,
}

#[derive(Debug)]
pub struct FrameSpec<'a, R, S, F = crate::scenario::NoFault> {
    pub scenario: &'a Scenario<R, S, F>,
    pub appearance: Appearance,
    pub width: WidthClass,
    /// This frame's own copy of the data folder (`--data-dir`), so what one frame writes never
    /// reaches the next. The template itself is never opened.
    pub data_dir: &'a Path,
}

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
    type Route: Route;
    type Seed: Seed;
    type Fault: Fault;
    type Root: Render + 'static;
    type State;

    /// The runner's name and output schema.
    fn identity() -> RunnerIdentity;

    fn sandbox_policy() -> SandboxPolicy;

    fn assets() -> Arc<dyn AssetSource>;

    fn scenarios() -> Result<Vec<AppScenario<Self>>, InvalidScenarioId>;

    fn prepare(home: &Path, cx: &mut App) -> Result<(), HookError>;

    fn before_window(
        frame: &FrameSpec<'_, Self::Route, Self::Seed, Self::Fault>,
        cx: &mut App,
    ) -> Result<(), HookError> {
        let _ = (frame, cx);
        Ok(())
    }

    fn mount(
        frame: &FrameSpec<'_, Self::Route, Self::Seed, Self::Fault>,
        window: &mut Window,
        cx: &mut App,
    ) -> Mounted<Self::Root, Self::State>;

    fn unmount(state: Self::State, cx: &mut App) {
        let _ = (state, cx);
    }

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
