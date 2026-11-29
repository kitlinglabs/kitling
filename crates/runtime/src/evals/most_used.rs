//! The AI harness Usage saw used most, for Set up evals to tick first.

use domain::harness::HarnessId;
use engine::commands::{CommandResult, LibraryCommand};

use crate::evals::{EvalError, execute, unexpected};
use crate::library::LibraryRuntime;

/// Reads the harness with the most sessions started at or after `since_ms` (Unix
/// milliseconds); `None` when Usage recorded none.
///
/// # Errors
///
/// Returns why the Library couldn't be read.
pub fn most_used_harness(
    runtime: &LibraryRuntime,
    since_ms: i64,
) -> Result<Option<HarnessId>, EvalError> {
    match execute(runtime, |generation| LibraryCommand::ReadMostUsedHarness {
        generation,
        since_ms,
    })? {
        CommandResult::MostUsedHarness { harness } => Ok(harness),
        _ => Err(unexpected("a read of the harness Usage saw used most")),
    }
}
