//! GPUI-free owner of one Kitling Library.
//!
//! The runtime composes the storage backends and the engine's `LibraryCoordinator`, admits work
//! through a per-Library scheduler (FIFO writes, interactive reads, background maintenance),
//! executes it, and runs the automatic Harness delivery and reconciliation a committed mutation
//! implies. It has no UI dependency: the desktop drives the three execution lanes from its own
//! executor and publishes outcomes to windows, while a command-line host calls
//! [`library::LibraryRuntime::execute`] and lets the runtime drive every lane synchronously.

pub(crate) mod agent_runs;
pub mod agent_spend;
pub mod catalog;
pub mod custom_harness;
pub mod discovery;
pub mod errors;
#[cfg(test)]
mod eval_test_support;
pub mod evals;
pub mod execution;
pub mod git;
pub mod harness_catalog;
pub mod harness_cli;
pub mod harness_host;
pub mod host;
pub mod ipc;
pub mod kitling_skill;
pub mod library;
pub mod library_folder;
pub mod marketplace_follows;
pub mod marketplace_publish;
pub mod opened_archives;
pub mod outcomes;
pub mod owner;
pub mod plugin_leftovers;
pub mod preferences;
mod private_fs;
mod process;
pub mod project_suggestions;
pub mod reconciliation_request;
pub mod revision_changes;
pub mod scheduling;
pub mod setup_preview;
pub mod sources;
#[cfg(test)]
mod test_support;
pub mod timing;
pub(crate) mod upstream_access;

/// Current wall-clock time as milliseconds since the Unix epoch.
#[must_use]
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}
