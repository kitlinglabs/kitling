//! GPUI-free owner of one Kitling Library.
//!
//! The runtime composes the storage backends and the engine's `LibraryCoordinator`, admits work
//! through a per-Library scheduler (FIFO writes, interactive reads, background maintenance),
//! executes it, and runs the automatic Harness delivery and reconciliation a committed mutation
//! implies. It has no UI dependency: the desktop drives the three execution lanes from its own
//! executor and publishes outcomes to windows, while a command-line host calls
//! [`library::LibraryRuntime::execute`] and lets the runtime drive every lane synchronously.
//!
//! - `library`: the composition root (`LibraryRuntime::open`) and lane-driving hooks.
//! - `scheduling`: per-Library admission, coalescing, and fairness.
//! - `execution`: lane execution and the scheduler follow-ups each outcome implies.
//! - `owner`: the process-lifetime exclusive ownership lock on a Library.
//! - `preferences`: persisted Harness enablement, last-selected Library, and agent write policy.
//! - `host`: executes `kitling.cli/1` requests against a runtime under the agent write policy.
//! - `ipc`: the per-user Unix socket server and client that carry those requests.
//! - `git`: the hardened git fetch: the `git` process, the machine-local cache and its lock, and
//!   reading a fetched folder into an `UpstreamSnapshot`.
//! - `catalog`: the signed Kitling catalog, its HTTPS refresh, and installing picks without git.
//! - `discovery`: the repositories Discover lists, read only by the app (no protocol request).
//! - `upstream_access`: the Access level of every upstream source operation, and the rate limits
//!   on update checks.
//! - `evals`: eval runs as one service: plan, start on the eval lane, cancel, and folder runs.
//! - `sources`: git sources and update checks: adding a git source, checking every source for
//!   updates, reading an update for review, and collecting the git cache.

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
