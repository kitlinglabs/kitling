//! Actions accepted by a GPUI [`crate::session::Session`].

use crate::app::NoCustomAction;
use serde::{Deserialize, Serialize};

/// Mouse button and click-count mode for pointer clicks.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ClickKind {
    #[default]
    Single,
    Double,
    Right,
}

/// How far the session advances GPUI's executor after dispatching an input.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
#[non_exhaustive]
pub enum StepMode {
    /// Drain queued tasks and redraw until idle (up to `max_rounds`), optionally advancing the
    /// simulated clock by the quiet period.
    Settled {
        #[serde(default = "default_settle_rounds")]
        max_rounds: usize,
        #[serde(default = "default_quiet_ms")]
        quiet_ms: u64,
    },
    /// Advance only `rounds` draw/tick cycles without waiting for full async completion.
    /// Exposes double-click, stale-completion, and reopen races.
    Burst {
        #[serde(default = "default_burst_rounds")]
        rounds: usize,
    },
}

const fn default_settle_rounds() -> usize {
    50
}

const fn default_quiet_ms() -> u64 {
    100
}

const fn default_burst_rounds() -> usize {
    1
}

impl Default for StepMode {
    fn default() -> Self {
        Self::Settled {
            max_rounds: default_settle_rounds(),
            quiet_ms: default_quiet_ms(),
        }
    }
}

/// Semantic selector for matching a painted element from [`crate::observe::ElementNode`].
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetQuery {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
}

impl TargetQuery {
    /// Whether the query specifies at least one constraint.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.id.is_none() && self.role.is_none() && self.label.is_none()
    }
}

/// Input, timing, viewport, or custom app action applied to a [`crate::session::Session`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub enum Action<C = NoCustomAction> {
    /// Click the center of the element whose exact GPUI `path` matches.
    ClickElement {
        path: Vec<String>,
        #[serde(default)]
        kind: ClickKind,
        #[serde(default)]
        step: StepMode,
    },
    /// Click the center of the unique visible element matching `target`.
    ClickTarget {
        target: TargetQuery,
        #[serde(default)]
        kind: ClickKind,
        #[serde(default)]
        step: StepMode,
    },
    /// Move, press, and release at logical viewport coordinates `(x, y)`.
    ClickPoint {
        x: f32,
        y: f32,
        #[serde(default)]
        kind: ClickKind,
        #[serde(default)]
        step: StepMode,
    },
    /// Move the pointer to the center of the element with exact `path` without clicking.
    HoverElement {
        path: Vec<String>,
        #[serde(default)]
        step: StepMode,
    },
    /// Move the pointer to logical viewport coordinates `(x, y)` without clicking.
    HoverPoint {
        x: f32,
        y: f32,
        #[serde(default)]
        step: StepMode,
    },
    /// Type each character as a real keystroke into the currently focused control.
    TypeText {
        text: String,
        #[serde(default)]
        step: StepMode,
    },
    /// Press and release one or more space-separated GPUI keystrokes (`"tab"`, `"cmd-k escape"`).
    Key {
        chord: String,
        #[serde(default)]
        step: StepMode,
    },
    /// Dispatch a pointer scroll wheel delta at `(x, y)`.
    Scroll {
        x: f32,
        y: f32,
        #[serde(default)]
        dx: f32,
        dy: f32,
        #[serde(default)]
        step: StepMode,
    },
    /// Resize the root window to `(width, height)` logical pixels.
    Resize {
        width: f32,
        height: f32,
        #[serde(default)]
        step: StepMode,
    },
    /// Advance the simulated test clock by `ms` milliseconds in 100 ms steps.
    AdvanceClock { ms: u64 },
    /// Complete any deferred headless sheet dismissals (`TestAppContext::complete_sheet_dismissals`).
    CompleteSheetDismissals,
    /// App-specific custom action handled by [`crate::app::BombadilApp::apply_custom`].
    Custom {
        action: C,
        #[serde(default)]
        step: StepMode,
    },
}

impl<C> Action<C> {
    /// Returns the stepping mode requested by this action.
    #[must_use]
    pub const fn step_mode(&self) -> StepMode {
        match self {
            Self::ClickElement { step, .. }
            | Self::ClickTarget { step, .. }
            | Self::ClickPoint { step, .. }
            | Self::HoverElement { step, .. }
            | Self::HoverPoint { step, .. }
            | Self::TypeText { step, .. }
            | Self::Key { step, .. }
            | Self::Scroll { step, .. }
            | Self::Resize { step, .. }
            | Self::Custom { step, .. } => *step,
            Self::AdvanceClock { .. } | Self::CompleteSheetDismissals => StepMode::Settled {
                max_rounds: default_settle_rounds(),
                quiet_ms: 0,
            },
        }
    }
}
