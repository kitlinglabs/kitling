//! Bounded settling, burst stepping, and simulated clock advancement over GPUI's executor.

use crate::action::StepMode;
use crate::backend::LiveBackend;
use crate::error::DriverError;
use gpui::BackgroundExecutor;
use std::time::Duration;

/// Chunk size used when advancing GPUI's simulated clock so chained timers fire in order.
pub const CLOCK_SLICE: Duration = Duration::from_millis(100);

/// Number of queued foreground and background tasks still pending on `executor`.
#[must_use]
pub fn queued_tasks(executor: &BackgroundExecutor) -> usize {
    executor.dispatcher().as_test().map_or(0, |dispatcher| {
        let (foreground, background) = dispatcher.scheduler().pending_task_counts();
        foreground + background
    })
}

/// Runs GPUI according to `mode` and reports whether the UI reached a settled state
/// (`queued_tasks == 0` after drawing).
pub(crate) fn step(backend: &mut LiveBackend, mode: StepMode) -> Result<bool, DriverError> {
    match mode {
        StepMode::Settled {
            max_rounds,
            quiet_ms,
        } => {
            let settled = if quiet_ms > 0 {
                let _ = settle_rounds(backend, max_rounds)?;
                advance_clock(backend, Duration::from_millis(quiet_ms), max_rounds)?
            } else {
                settle_rounds(backend, max_rounds)?
            };
            Ok(settled)
        }
        StepMode::Burst { rounds } => {
            let executor = backend.executor();
            for _ in 0..rounds {
                let _ = executor.tick();
                backend.draw_all()?;
            }
            if rounds == 0 {
                backend.draw_all()?;
            }
            Ok(queued_tasks(&backend.executor()) == 0)
        }
    }
}

/// Advances GPUI's simulated clock by `duration` in [`CLOCK_SLICE`] chunks, settling after each.
pub(crate) fn advance_clock(
    backend: &mut LiveBackend,
    duration: Duration,
    max_rounds: usize,
) -> Result<bool, DriverError> {
    if duration.is_zero() {
        return settle_rounds(backend, max_rounds);
    }
    let mut remaining = duration;
    let mut settled = true;
    while !remaining.is_zero() {
        let slice = remaining.min(CLOCK_SLICE);
        backend.advance_clock(slice);
        settled = settle_rounds(backend, max_rounds)?;
        remaining -= slice;
    }
    Ok(settled)
}

fn settle_rounds(backend: &mut LiveBackend, max_rounds: usize) -> Result<bool, DriverError> {
    if max_rounds == 0 {
        backend.draw_all()?;
        return Ok(queued_tasks(&backend.executor()) == 0);
    }
    for _ in 0..max_rounds {
        backend.run_until_parked();
        backend.draw_all()?;
        if queued_tasks(&backend.executor()) == 0 {
            return Ok(true);
        }
    }
    Ok(false)
}
