//! Bounded settling, burst stepping, and simulated clock advancement over GPUI's executor,
//! on `gpui-verify`'s [`settle_within`] and [`advance_within`].

use crate::action::StepMode;
use crate::backend::LiveBackend;
use crate::error::DriverError;
use gpui_verify::driver::{Driver as _, advance_within, queued_tasks, settle_within};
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
                let _ = settle_within(backend, max_rounds)?;
                advance_within(backend, Duration::from_millis(quiet_ms), max_rounds)?
            } else {
                settle_within(backend, max_rounds)?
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
