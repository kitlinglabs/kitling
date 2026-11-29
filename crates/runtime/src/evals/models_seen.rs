//! The models Usage saw each AI harness run on, for eval setup to offer.

use engine::commands::{CommandResult, LibraryCommand};
use engine::insights::models_seen::HarnessModelsSeen;

use crate::evals::{EvalError, execute, unexpected};
use crate::library::LibraryRuntime;

/// Reads the models each harness's recorded sessions ran on, recent first, and the harness with
/// the most sessions started at or after `since_ms` (Unix milliseconds).
///
/// # Errors
///
/// Returns why the Library couldn't be read.
pub fn harness_models_seen(
    runtime: &LibraryRuntime,
    since_ms: i64,
) -> Result<HarnessModelsSeen, EvalError> {
    match execute(runtime, |generation| {
        LibraryCommand::ReadHarnessModelsSeen {
            generation,
            since_ms,
        }
    })? {
        CommandResult::HarnessModelsSeen { seen } => Ok(seen),
        _ => Err(unexpected("a read of the models Usage saw")),
    }
}
