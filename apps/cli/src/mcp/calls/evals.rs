//! The eval loop's tools as `kitling.cli/1` eval requests (docs/mcp-agent-ux-plan.md, Phase 5).
//!
//! Each tool sends one request, except `eval_status` when the call carries a `progressToken`:
//! it then waits in steps, one per trial the run starts, and reports each as an MCP progress
//! notification, until the run ends or the wait is over.

use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use super::{Calls, Failure, Library, Progress, flag, number, object, pick, required, text};
use crate::mcp::present::Format;
use crate::mcp::tools::DEFAULT_EVAL_WAIT;

/// Runs the eval tool `tool`.
pub(super) fn call<L: Library>(
    calls: &mut Calls<'_, L>,
    tool: &str,
    arguments: &Map<String, Value>,
    progress: Option<Progress<'_>>,
) -> Result<Value, Failure> {
    match tool {
        "eval_run" => {
            let mut fields = pick(arguments, &["revision_id", "harnesses", "cases", "trials"]);
            fields.insert(
                "skill".to_owned(),
                Value::from(required(arguments, "slug_or_id")?),
            );
            let op = if flag(arguments, "dry_run")? {
                "eval_plan"
            } else {
                "eval_start"
            };
            calls.send(op, fields).map(super::Reply::into_result)
        }
        "eval_status" => status(calls, arguments, progress),
        "eval_cancel" => calls
            .send("eval_cancel", pick(arguments, &["run_id"]))
            .map(super::Reply::into_result),
        "eval_results" => {
            let format = Format::parse(arguments.get("response_format"))?;
            let mut fields = pick(arguments, &["run_id"]);
            match (text(arguments, "run_id")?, text(arguments, "slug_or_id")?) {
                (Some(_), None) => {}
                (None, Some(skill)) => {
                    fields.insert("skill".to_owned(), Value::from(skill));
                }
                _ => {
                    return Err(Failure::usage(
                        "Name the run with run_id, or a skill with slug_or_id for its newest \
                         run: one of the two.",
                    ));
                }
            }
            fields.insert(
                "detailed".to_owned(),
                Value::Bool(format == Format::Detailed),
            );
            calls
                .send("eval_results", fields)
                .map(super::Reply::into_result)
        }
        "eval_trial" => calls
            .send(
                "eval_trial",
                pick(arguments, &["run_id", "trial_id", "offset"]),
            )
            .map(super::Reply::into_result),
        "eval_suite_get" | "eval_cases_draft" => {
            let skill = required(arguments, "slug_or_id")?;
            let op = if tool == "eval_suite_get" {
                "eval_suite_get"
            } else {
                "eval_cases_draft"
            };
            calls
                .send(
                    op,
                    Map::from_iter([("skill".to_owned(), Value::from(skill))]),
                )
                .map(super::Reply::into_result)
        }
        _ => {
            let mut fields = pick(arguments, &["if_match", "cases", "remove"]);
            fields.insert(
                "skill".to_owned(),
                Value::from(required(arguments, "slug_or_id")?),
            );
            calls
                .send("eval_suite_save", fields)
                .map(super::Reply::into_result)
        }
    }
}

/// `eval_status`: one long poll, or with a progress callback, one per trial until the run ends
/// or `wait_seconds` is over.
fn status<L: Library>(
    calls: &mut Calls<'_, L>,
    arguments: &Map<String, Value>,
    progress: Option<Progress<'_>>,
) -> Result<Value, Failure> {
    let run_id = required(arguments, "run_id")?;
    let wait = number(arguments, "wait_seconds")?.map_or(DEFAULT_EVAL_WAIT, |seconds| {
        u32::try_from(seconds).unwrap_or(u32::MAX)
    });
    let request = |seconds: u32, after: Option<u64>| {
        let mut fields = Map::from_iter([
            ("run_id".to_owned(), Value::from(run_id)),
            ("wait_seconds".to_owned(), Value::from(seconds)),
        ]);
        if let Some(after) = after {
            fields.insert("after".to_owned(), Value::from(after));
        }
        fields
    };
    let Some(report) = progress else {
        return calls
            .send("eval_status", request(wait, None))
            .map(super::Reply::into_result);
    };
    let deadline = Instant::now() + Duration::from_secs(u64::from(wait));
    let mut seen = 0;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let seconds = u32::try_from(left.as_secs()).unwrap_or(u32::MAX);
        let reply = object(
            calls
                .send("eval_status", request(seconds, Some(seen)))?
                .into_result(),
        );
        let started = reply
            .get("trials_started")
            .and_then(Value::as_u64)
            .unwrap_or(seen);
        if started > seen {
            seen = started;
            report(
                reply
                    .get("trial")
                    .and_then(Value::as_u64)
                    .unwrap_or(started),
                reply.get("of").and_then(Value::as_u64),
                reply
                    .get("progress")
                    .and_then(Value::as_str)
                    .unwrap_or("running"),
            );
        }
        let running = reply.get("state").and_then(Value::as_str) == Some("running");
        if !running || seconds == 0 {
            return Ok(Value::Object(reply));
        }
    }
}
