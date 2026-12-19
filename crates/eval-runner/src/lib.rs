//! Each harness is driven by data, its spec's `[headless]` section, and one transport
//! (`harnesses::trial::TrialTransport`, print mode or ACP) turns its output into one normalized
//! event stream. Isolation comes from the harness's own configuration variables, flags and
//! sandbox, never from a sandbox Kitling builds, and no trial bypasses a harness's sandbox or
//! approvals.
//!
//! This crate only runs trials; `runtime::evals` plans, schedules and records runs over it, and
//! `kitling eval` reaches it for folder skills, drafted tests and MCP evals. Nothing else depends
//! on it.

pub mod arm;
pub mod catalog;
pub mod draft;
mod environment;
pub mod helper;
pub mod judge;
pub mod mcp;
pub mod probe;
mod process;
pub mod runner;
mod stand_ins;
pub mod trial;

#[cfg(test)]
mod tests;
