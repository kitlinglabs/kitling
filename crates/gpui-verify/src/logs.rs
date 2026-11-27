//! Captures `tracing` warnings and errors while a scenario runs, for the result line's `logs`.
//!
//! The runner installs this as the process's only subscriber instead of the app's logging, which
//! would write log files outside the sandbox.

use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::prelude::*;

/// Warnings and errors logged since the last [`LogCapture::take`].
#[derive(Clone, Debug, Default)]
pub struct LogCapture {
    lines: Arc<Mutex<Vec<String>>>,
}

impl LogCapture {
    /// Installs the capture as the global subscriber.
    ///
    /// # Errors
    ///
    /// Fails when another global subscriber is already installed.
    pub fn install() -> Result<Self, tracing::subscriber::SetGlobalDefaultError> {
        let capture = Self::default();
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry().with(capture.clone()),
        )?;
        Ok(capture)
    }

    /// Drains what was captured.
    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.lines.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl<S: Subscriber> Layer<S> for LogCapture {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let metadata = event.metadata();
        // `Level` orders by verbosity: ERROR < WARN < INFO.
        if *metadata.level() > Level::WARN {
            return;
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        let mut line = format!(
            "{} {}: {}",
            metadata.level(),
            metadata.target(),
            fields.message
        );
        if !fields.rest.is_empty() {
            let _ = write!(line, " {}", fields.rest.join(" "));
        }
        self.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(line);
    }
}

#[derive(Default)]
struct Fields {
    message: String,
    rest: Vec<String>,
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            value.clone_into(&mut self.message);
        } else {
            self.rest.push(format!("{}={value}", field.name()));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else {
            self.rest.push(format!("{}={value:?}", field.name()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_warnings_and_errors_are_captured_with_their_fields() {
        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::registry().with(capture.clone());
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("ignored");
            tracing::warn!(target: "app", error = "boom", "update check failed");
            tracing::error!(target: "app", "gone");
        });
        assert_eq!(
            capture.take(),
            [
                "WARN app: update check failed error=boom",
                "ERROR app: gone",
            ]
        );
        assert!(capture.take().is_empty());
    }
}
