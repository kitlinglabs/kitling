//! Application seam for driving a GPUI app inside a [`crate::session::Session`].

#![expect(
    clippy::empty_enums,
    reason = "`NoCustomAction` is an uninhabited serde marker; `!` cannot derive `Deserialize`"
)]

use gpui::{App, AssetSource, Entity, Pixels, Render, Size, Window};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::fmt;
use std::sync::Arc;

/// Outcome of attempting to apply one action before observing the resulting state.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ActionOutcome {
    /// The action was dispatched to the window or app.
    Applied,
    /// The action was rejected before dispatch (e.g. stale target, out-of-bounds point).
    /// Reported as `not_applied` on the next state without ending the session.
    NotApplied(String),
}

impl ActionOutcome {
    /// Returns the rejection reason when [`Self::NotApplied`].
    #[must_use]
    pub fn not_applied_reason(&self) -> Option<&str> {
        match self {
            Self::Applied => None,
            Self::NotApplied(reason) => Some(reason),
        }
    }
}

/// Uninhabited custom action for apps that need no app-specific actions.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum NoCustomAction {}

/// Mounted root view returned by [`BombadilApp::mount`].
///
/// GPUI requires `open_window` to receive the app's actual root view (`Entity<V>`) directly
/// without an intermediate wrapper view (for example, `gpui_component::Root` downcasts the
/// window's root entity). Carrying `ready` alongside `root` lets mounting report an error cleanly
/// while still handing GPUI a valid root view to tear down.
pub struct Mounted<V, E> {
    pub root: Entity<V>,
    pub ready: Result<(), E>,
}

impl<V, E> Mounted<V, E> {
    /// Constructs a successfully mounted root view.
    #[must_use]
    pub const fn ok(root: Entity<V>) -> Self {
        Self {
            root,
            ready: Ok(()),
        }
    }
}

/// An application that can be driven by `bombadil-gpui`.
pub trait BombadilApp: Sized + 'static {
    type Root: Render + 'static;
    type CustomAction: DeserializeOwned + fmt::Debug;
    type Error: std::error::Error + Send + Sync + 'static;

    /// Driver name emitted in Bombadil's `initialized` handshake.
    fn name(&self) -> &str;

    /// Asset source used when opening an offscreen platform window.
    fn assets(&self) -> Arc<dyn AssetSource>;

    /// Initial logical window size.
    fn initial_size(&self) -> Size<Pixels>;

    /// One-time app initialization inside the GPUI `App` before opening the root window.
    fn prepare(&mut self, cx: &mut App) -> Result<(), Self::Error>;

    /// Mounts the root view directly as the window's root entity.
    fn mount(&mut self, window: &mut Window, cx: &mut App) -> Mounted<Self::Root, Self::Error>;

    /// Re-mounts the app into a newly sized offscreen window while preserving live app state
    /// (used when resizing an offscreen platform window synchronously). Defaults to [`Self::mount`].
    fn remount(&mut self, window: &mut Window, cx: &mut App) -> Mounted<Self::Root, Self::Error> {
        self.mount(window, cx)
    }

    /// Releases any process-wide state owned by the mounted app before the window closes.
    fn unmount(&mut self, _cx: &mut App) {}

    /// Optional grey-box JSON attached under `state.app` on every observation
    /// (e.g. active route, store counts, frame rules, logs).
    fn observe_extra(&self, _window: &Window, _cx: &App) -> Option<serde_json::Value> {
        None
    }

    /// Handles an app-specific custom action (e.g. fault injection, theme toggle, deep link).
    fn apply_custom(
        &mut self,
        _action: Self::CustomAction,
        _window: &mut Window,
        _cx: &mut App,
    ) -> ActionOutcome {
        ActionOutcome::NotApplied("custom actions are not supported".to_owned())
    }
}
