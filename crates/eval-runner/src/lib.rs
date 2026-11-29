//! Running harnesses headless for eval trials (docs/evals-plan.md, Runner).
//!
//! Each harness is driven by data, its spec's `[headless]` section, and one transport
//! (`harnesses::trial::TrialTransport`, print mode or ACP) turns its output into one normalized
//! event stream. Isolation comes from the harness's
//! own configuration variables, flags and sandbox, never from a sandbox Kitling builds, and no
//! trial bypasses a harness's sandbox or approvals.
//!
//! This crate only runs trials; `runtime::evals` plans, schedules and records runs over it, and
//! `kitling eval` reaches it for folder skills, drafted tests and MCP evals. Nothing else depends
//! on it.
//!
//! - `arm`: a skill under eval, from a Revision's files or a skill folder.
//! - `probe`: whether a harness is installed and new enough.
//! - `catalog`: the models a harness offers and the efforts each takes, from the harness itself.
//! - `environment`: the child's allowlisted environment.
//! - `process`: one child in its own process group, with a deadline, cancel and early stop.
//! - `stand_ins`: logging stand-ins for the CLIs a case names.
//! - `helper`: one-shot questions to Claude Code in a JSON schema, for judges and drafts.
//! - `draft`: drafted tests from a skill's description, for the person to edit.
//! - `judge`: model judges for `llm` graders, read-only and labelled as such.
//! - `mcp`: MCP eval trials: Claude Code with exactly one MCP server, measured per call.
//! - `trial`: one trial, from temporary home to graded outcome.
//! - `runner`: a whole run, with confirm trials for changed cases.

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
