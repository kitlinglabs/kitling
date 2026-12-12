//! Bombadil external-driver JSONL v0 protocol adapter.
//!
//! Isolated here so any future upstream protocol revision touches only this module.
//! Speaks the same wire contract as `antithesishq/bombadil-drivers/drivers/rune`:
//!
//! 1. Driver emits `{"type":"initialized","protocol":0,"name":"..."}` followed by the initial
//!    `{"type":"state",...}` message (and raw PNG bytes if `blobs` is present).
//! 2. Host sends `{"type":"apply_action","action":...}` or `{"type":"terminate"}` one per line.
//! 3. Driver emits one `state` message per `apply_action` (with `not_applied` if rejected).
//! 4. EOF or `terminate` ends the session cleanly; malformed requests emit `{"type":"error",...}`.

use crate::action::Action;
use crate::app::{ActionOutcome, BombadilApp};
use crate::error::{DriverError, ProtocolError};
use crate::session::{Session, StepOutput};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::time::{SystemTime, UNIX_EPOCH};

/// Wire protocol version implemented by this module.
pub const PROTOCOL_VERSION: u32 = 0;

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request {
    ApplyAction { action: Value },
    Terminate,
}

/// Runs Bombadil's JSONL v0 session loop over `input` and `output` until `terminate` or EOF.
///
/// Reserve `output` strictly for protocol messages; direct all application logs to `stderr`.
///
/// # Errors
///
/// Returns [`DriverError`] on I/O failure, malformed RPC request, or fatal GPUI window error.
pub fn run_jsonl<A: BombadilApp>(
    session: &mut Session<A>,
    input: impl BufRead,
    mut output: impl Write,
) -> Result<(), DriverError> {
    let result = run_loop(session, input, &mut output);
    if let Err(error) = &result {
        let _ = send_frame(
            &mut output,
            &json!({ "type": "error", "message": error.to_string() }),
            None,
        );
    }
    result
}

fn run_loop<A: BombadilApp>(
    session: &mut Session<A>,
    input: impl BufRead,
    output: &mut impl Write,
) -> Result<(), DriverError> {
    send_frame(
        output,
        &json!({
            "type": "initialized",
            "protocol": PROTOCOL_VERSION,
            "name": session.name(),
        }),
        None,
    )?;

    let mut previous_us = 0u64;
    let initial = session.observe()?;
    send_state(output, &initial, &mut previous_us)?;

    for line in input.lines() {
        let line = line.map_err(ProtocolError::Io)?;
        if line.trim().is_empty() {
            continue;
        }
        let request: Request = serde_json::from_str(&line).map_err(ProtocolError::Json)?;
        match request {
            Request::Terminate => return Ok(()),
            Request::ApplyAction { action } => {
                let output_step = match serde_json::from_value::<Action<A::CustomAction>>(action) {
                    Ok(parsed) => session.step(parsed)?,
                    Err(error) => {
                        let mut observed = session.observe()?;
                        observed.outcome =
                            ActionOutcome::NotApplied(format!("unsupported action: {error}"));
                        observed
                    }
                };
                send_state(output, &output_step, &mut previous_us)?;
            }
        }
    }

    Ok(())
}

fn send_state(
    output: &mut impl Write,
    step: &StepOutput,
    previous_us: &mut u64,
) -> Result<(), DriverError> {
    let now_us = monotonic_timestamp_us(previous_us)?;
    let state_value = serde_json::to_value(&step.observation).map_err(ProtocolError::Json)?;
    let mut message = json!({
        "type": "state",
        "settled": step.observation.settled,
        "state": state_value,
        "timestamp_us": now_us,
    });
    if let Some(reason) = step.outcome.not_applied_reason() {
        message["not_applied"] = Value::String(reason.to_owned());
    }
    if let Some(png) = &step.screenshot_png {
        message["blobs"] = json!([{
            "name": "screenshot",
            "media_type": "image/png",
            "bytes": png.len(),
        }]);
    }
    send_frame(output, &message, step.screenshot_png.as_deref())
}

fn monotonic_timestamp_us(previous_us: &mut u64) -> Result<u64, ProtocolError> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ProtocolError::ClockBeforeEpoch)?;
    let current = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
    let next = current.max(*previous_us);
    *previous_us = next;
    Ok(next)
}

fn send_frame(
    output: &mut impl Write,
    message: &Value,
    blob: Option<&[u8]>,
) -> Result<(), DriverError> {
    serde_json::to_writer(&mut *output, message).map_err(ProtocolError::Json)?;
    output.write_all(b"\n").map_err(ProtocolError::Io)?;
    if let Some(bytes) = blob {
        output.write_all(bytes).map_err(ProtocolError::Io)?;
    }
    output.flush().map_err(ProtocolError::Io)?;
    Ok(())
}
