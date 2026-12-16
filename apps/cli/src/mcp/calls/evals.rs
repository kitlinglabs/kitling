//! The eval loop's tools as `kitling.cli/1` eval requests.
//!
//! Each tool sends one request, except `eval_status` when the call carries a `progressToken`:
//! it then waits in steps, one per trial the run starts, and reports each as an MCP progress
//! notification, until the run ends or the wait is over.

use std::time::{Duration, Instant};

use protocol::{evals::EvalRunFields, request::Request};
use serde_json::{Map, Value};

use super::{Failure, Library, Progress, Reply, flag, number, object, optional, required, text};
use crate::mcp::present::Format;
use crate::mcp::tools::DEFAULT_EVAL_WAIT;

pub(super) fn call(
    library: &mut impl Library,
    tool: &str,
    arguments: &Map<String, Value>,
    progress: Option<Progress<'_>>,
) -> Result<Value, Failure> {
    let given = |key| text(arguments, key).map(|value| value.map(str::to_owned));
    let needed = |key| required(arguments, key).map(str::to_owned);
    let request = match tool {
        "eval_run" => {
            let fields = EvalRunFields {
                skill: needed("slug_or_id")?,
                revision_id: given("revision_id")?,
                harnesses: optional(arguments, "harnesses")?.unwrap_or_default(),
                cases: optional(arguments, "cases")?.unwrap_or_default(),
                trials: optional(arguments, "trials")?,
            };
            if flag(arguments, "dry_run")? {
                Request::EvalPlan(fields)
            } else {
                Request::EvalStart(fields)
            }
        }
        "eval_status" => return status(library, arguments, progress),
        "eval_cancel" => Request::EvalCancel {
            run_id: needed("run_id")?,
        },
        "eval_results" => {
            let format = Format::parse(arguments.get("response_format"))?;
            let (run_id, skill) = (given("run_id")?, given("slug_or_id")?);
            if run_id.is_some() == skill.is_some() {
                return Err(Failure::usage(
                    "Name the run with run_id, or a skill with slug_or_id for its newest run: \
                     one of the two.",
                ));
            }
            Request::EvalResultsGet {
                run_id,
                skill,
                detailed: format == Format::Detailed,
            }
        }
        "eval_trial" => Request::EvalTrialGet {
            run_id: needed("run_id")?,
            trial_id: needed("trial_id")?,
            offset: number(arguments, "offset")?.unwrap_or_default(),
        },
        "eval_suite_get" => Request::EvalSuiteGet {
            skill: needed("slug_or_id")?,
        },
        "eval_cases_draft" => Request::EvalCasesDraft {
            skill: needed("slug_or_id")?,
        },
        _ => Request::EvalSuiteSave {
            skill: needed("slug_or_id")?,
            if_match: needed("if_match")?,
            cases: optional(arguments, "cases")?.unwrap_or_default(),
            remove: optional(arguments, "remove")?.unwrap_or_default(),
        },
    };
    library.send(request).map(Reply::into_result)
}

fn status(
    library: &mut impl Library,
    arguments: &Map<String, Value>,
    progress: Option<Progress<'_>>,
) -> Result<Value, Failure> {
    let run_id = required(arguments, "run_id")?;
    let wait = number(arguments, "wait_seconds")?.map_or(DEFAULT_EVAL_WAIT, |seconds| {
        u32::try_from(seconds).unwrap_or(u32::MAX)
    });
    let request = |wait_seconds: u32, after: Option<u64>| Request::EvalStatus {
        run_id: run_id.to_owned(),
        wait_seconds,
        after,
    };
    let Some(report) = progress else {
        return library.send(request(wait, None)).map(Reply::into_result);
    };
    let deadline = Instant::now() + Duration::from_secs(u64::from(wait));
    let mut seen = 0;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let seconds = u32::try_from(left.as_secs()).unwrap_or(u32::MAX);
        let reply = object(library.send(request(seconds, Some(seen)))?.into_result());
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
