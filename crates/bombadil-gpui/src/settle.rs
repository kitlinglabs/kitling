//! Bounded settling, burst stepping, and simulated clock advancement over GPUI's executor,
//! on `gpui-verify`'s [`Driver`] and its clock slice ([`QUIET_PERIOD`]).

use crate::action::StepMode;
use crate::backend::LiveBackend;
use crate::error::DriverError;
use gpui_verify::driver::{Driver as _, QUIET_PERIOD, queued_tasks};
use std::time::Duration;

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

/// Advances GPUI's simulated clock by `duration` in [`QUIET_PERIOD`] slices, so chained timers
/// fire in order, settling after each.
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
        let slice = remaining.min(QUIET_PERIOD);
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
