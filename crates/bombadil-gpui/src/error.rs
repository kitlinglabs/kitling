//! Typed error types for `bombadil-gpui`.

use std::fmt;

/// Boxed app-supplied error returned from [`crate::app::BombadilApp`] hooks.
pub type AppError = Box<dyn std::error::Error + Send + Sync + 'static>;

/// Failure while opening, driving, observing, or closing a GPUI [`crate::session::Session`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DriverError {
    #[error("app preparation failed: {0}")]
    Prepare(#[source] AppError),
    #[error("app mount failed: {0}")]
    Mount(#[source] AppError),
    #[error("window could not be opened: {0}")]
    OpenWindow(String),
    #[error(transparent)]
    WindowGone(#[from] gpui_verify::driver::WindowGone),
    /// A resize removed the root window and neither a window of the new size nor one of the
    /// old size could replace it: the session has nothing left to drive.
    #[error(
        "the root window is lost: resizing failed ({resize}) and reopening it at its previous \
         size failed ({reopen})"
    )]
    RootLost {
        resize: Box<Self>,
        reopen: Box<Self>,
    },
    /// The session lost its root window ([`Self::RootLost`]) and drives nothing more.
    #[error("the session is closed: it lost its root window")]
    SessionLost,
    #[error("screenshot capture failed: {0}")]
    Screenshot(String),
    #[error("screenshot encoding failed: {0}")]
    EncodeImage(#[source] image::ImageError),
    #[error("protocol error: {0}")]
    Protocol(#[from] ProtocolError),
}

impl DriverError {
    pub(crate) fn open_window(error: impl fmt::Display) -> Self {
        Self::OpenWindow(error.to_string())
    }

    pub(crate) fn screenshot(error: impl fmt::Display) -> Self {
        Self::Screenshot(error.to_string())
    }
}

/// Failure while reading or writing Bombadil's JSONL protocol stream.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ProtocolError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("system clock predates unix epoch")]
    ClockBeforeEpoch,
}
