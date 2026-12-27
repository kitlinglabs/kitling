//! Every `kitling eval mcp <suite>` trial starts from a fresh sandbox: an empty HOME and
//! Library, seeded from the suite's `library.json` through `kitling.cli/1`. Claude Code then
//! answers the case prompt headless with only `kitling mcp` serving that Library, its HOME
//! pointed into the sandbox, so installs land in the sandbox's harness folders. A read-only case
//! is graded on its final answer, a write case on the Library state it left, read back in
//! process; then the sandbox is deleted.
//!
//! The report holds counts only: per case, passes, graded tries and infrastructure failures, and
//! per trial, tool calls to the server, the ones that failed, tokens and wall time. Why a trial
//! failed goes to stderr as the run goes, never into the report.

pub mod grade;
pub mod sandbox;
pub mod suite;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use domain::eval_result::{CaseCounts, InfrastructureReason, TrialOutcome};
use domain::eval_suite::{CaseId, CaseSplit};
use domain::harness::HarnessId;
use eval_runner::mcp::{McpTrialRequest, run_mcp_trial};
use eval_runner::probe::HarnessSetup;
use harnesses::trial::Env;
use serde::Serialize;

use crate::args::{McpEvalArgs, SplitChoice};
use crate::eval::{CANCELLED_EXIT_CODE, fail, lookup};
use crate::signals::interrupt_flag;
use sandbox::Sandbox;
use suite::{McpCase, McpGrader, McpSuite};

pub const REPORT_SCHEMA: &str = "kitling.mcp-eval-report/1";

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrialReport {
    pub outcome: &'static str,
    pub tool_calls: u32,
    pub tool_errors: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub wall_ms: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaseReport {
    pub id: CaseId,
    pub split: CaseSplit,
    pub grader: &'static str,
    pub counts: CaseCounts,
    pub trials: Vec<TrialReport>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpEvalReport {
    pub schema: &'static str,
    pub harness: &'static str,
    pub harness_version: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub kitling_version: &'static str,
    pub ran_at_unix: u64,
    pub trials_per_case: u32,
    pub cases: Vec<CaseReport>,
}

pub struct RunOptions<'a> {
    pub trials: u32,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub timeout: Duration,
    pub budget_usd: Option<&'a str>,
    pub kitling: &'a Path,
    pub scratch: &'a Path,
}

pub fn run(arguments: &McpEvalArgs, json: bool) -> i32 {
    let suite = match suite::read(&arguments.suite) {
        Ok(suite) => suite,
        Err(error) => return fail(error),
    };
    let cases = select(&suite, arguments);
    if cases.is_empty() {
        return fail("no case matches --split and --case");
    }
    let setup = match eval_runner::probe::probe(HarnessId::ClaudeCode, &lookup) {
        Ok(setup) => setup,
        Err(error) => return fail(error),
    };
    let kitling = match server_binary(arguments) {
        Ok(path) => path,
        Err(error) => return fail(format!("couldn't find the kitling binary: {error}")),
    };
    let scratch = match tempfile::Builder::new()
        .prefix("kitling-mcp-eval-")
        .tempdir()
    {
        Ok(folder) => folder,
        Err(error) => return fail(format!("couldn't make a scratch folder: {error}")),
    };
    eprintln!(
        "Running {} cases × {} trials in Claude Code {}. Each trial is a real Claude Code \
         session and spends from your own Claude login.",
        cases.len(),
        arguments.trials,
        setup.version
    );
    let options = RunOptions {
        trials: arguments.trials,
        model: arguments.model.as_deref(),
        effort: arguments
            .effort
            .as_ref()
            .map(domain::eval_suite::EvalEffort::as_str),
        timeout: Duration::from_secs(arguments.limits.timeout),
        budget_usd: arguments.limits.budget_usd.as_deref(),
        kitling: &kitling,
        scratch: scratch.path(),
    };
    let Some(report) = run_suite(&suite, &cases, &setup, &options, &lookup, &interrupt_flag())
    else {
        eprintln!("\r\x1b[2Kkitling: the run was stopped before it finished");
        return CANCELLED_EXIT_CODE;
    };
    let encoded = match serde_json::to_string_pretty(&report) {
        Ok(encoded) => encoded,
        Err(error) => return fail(format!("couldn't encode the report: {error}")),
    };
    if let Some(out) = &arguments.out {
        if let Err(error) = std::fs::write(out, format!("{encoded}\n")) {
            return fail(format!("couldn't write {}: {error}", out.display()));
        }
        eprintln!("Wrote {}", out.display());
    }
    if json {
        crate::output::stdout(&format!("{encoded}\n"));
    } else {
        crate::output::stdout(&text_report(&report));
    }
    0
}

fn server_binary(arguments: &McpEvalArgs) -> std::io::Result<std::path::PathBuf> {
    arguments
        .server
        .clone()
        .map_or_else(std::env::current_exe, Ok)
}

fn select<'s>(suite: &'s McpSuite, arguments: &McpEvalArgs) -> Vec<&'s McpCase> {
    suite
        .cases
        .iter()
        .filter(|case| match arguments.split {
            SplitChoice::All => true,
            SplitChoice::Tuning => case.split == CaseSplit::Tuning,
            SplitChoice::HeldOut => case.split == CaseSplit::HeldOut,
        })
        .filter(|case| arguments.cases.is_empty() || arguments.cases.contains(&case.id))
        .collect()
}

/// Every case's trials, or `None` when `cancel` was set before they were done.
#[must_use]
pub fn run_suite(
    suite: &McpSuite,
    cases: &[&McpCase],
    setup: &HarnessSetup,
    options: &RunOptions<'_>,
    env: Env<'_>,
    cancel: &AtomicBool,
) -> Option<McpEvalReport> {
    let mut reported_model = None;
    let mut reports = Vec::with_capacity(cases.len());
    for case in cases {
        let mut counts = CaseCounts::default();
        let mut trials = Vec::new();
        for number in 1..=options.trials {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            eprint!("\r\x1b[2K{}: trial {number} of {}", case.id, options.trials);
            let (outcome, trial, model) = run_one(suite, case, setup, options, env, cancel);
            reported_model = reported_model.take().or(model);
            counts.record(&outcome);
            trials.push(trial);
        }
        reports.push(CaseReport {
            id: case.id.clone(),
            split: case.split,
            grader: match case.grader {
                McpGrader::Answer(_) => "answer",
                McpGrader::State(_) => "state",
            },
            counts,
            trials,
        });
    }
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    eprint!("\r\x1b[2K");
    Some(McpEvalReport {
        schema: REPORT_SCHEMA,
        harness: HarnessId::ClaudeCode.wire_value(),
        harness_version: setup.version.clone(),
        model: options
            .model
            .map(str::to_owned)
            .or(reported_model)
            .unwrap_or_else(|| "default".to_owned()),
        effort: options.effort.map(str::to_owned),
        kitling_version: env!("CARGO_PKG_VERSION"),
        ran_at_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs()),
        trials_per_case: options.trials,
        cases: reports,
    })
}

fn run_one(
    suite: &McpSuite,
    case: &McpCase,
    setup: &HarnessSetup,
    options: &RunOptions<'_>,
    env: Env<'_>,
    cancel: &AtomicBool,
) -> (TrialOutcome, TrialReport, Option<String>) {
    let infrastructure = |detail: String| {
        eprintln!("\r\x1b[2K{}: couldn't run: {detail}", case.id);
        (
            TrialOutcome::Infrastructure {
                reason: InfrastructureReason::Setup { detail },
            },
            TrialReport {
                outcome: "infrastructure",
                tool_calls: 0,
                tool_errors: 0,
                input_tokens: 0,
                output_tokens: 0,
                wall_ms: 0,
            },
            None,
        )
    };
    let sandbox = match Sandbox::new(options.scratch)
        .and_then(|sandbox| sandbox::seed(&sandbox, &suite.seed).map(|()| sandbox))
    {
        Ok(sandbox) => sandbox,
        Err(error) => return infrastructure(error.to_string()),
    };
    let server = sandbox.server(options.kitling);
    let run = run_mcp_trial(
        &McpTrialRequest {
            setup,
            prompt: &case.prompt,
            server: &server,
            model: options.model,
            effort: options.effort,
            timeout: options.timeout,
            budget_usd: options.budget_usd,
            scratch: options.scratch,
            env,
        },
        cancel,
    );
    let graded = match (&run.infrastructure, &run.unfinished, &case.grader) {
        (Some(reason), _, _) => Err(TrialOutcome::Infrastructure {
            reason: reason.clone(),
        }),
        // Never graded: a right answer before a hang is still a hang.
        (None, Some(reason), _) => Err(failed(reason.clone())),
        (None, None, McpGrader::Answer(expected)) => {
            if grade::answer_matches(expected, &run.answer) {
                Ok(())
            } else {
                Err(failed(format!(
                    "answered {:?}, expected {expected:?}",
                    run.answer.trim()
                )))
            }
        }
        (None, None, McpGrader::State(checks)) => sandbox
            .open()
            .map_err(|error| TrialOutcome::Infrastructure {
                reason: InfrastructureReason::Setup {
                    detail: format!("couldn't read the Library back: {error}"),
                },
            })
            .and_then(|library| grade::check_state(&library, checks).map_err(failed)),
    };
    let outcome = match graded {
        Ok(()) => TrialOutcome::Pass,
        Err(outcome) => {
            match &outcome {
                TrialOutcome::Infrastructure { reason } => {
                    eprintln!("\r\x1b[2K{}: couldn't finish: {reason}", case.id);
                }
                TrialOutcome::Fail { failed } => {
                    for failure in failed {
                        eprintln!("\r\x1b[2K{}: failed: {}", case.id, failure.observed);
                    }
                }
                TrialOutcome::Pass => {}
            }
            outcome
        }
    };
    let trial = TrialReport {
        outcome: outcome.wire_value(),
        tool_calls: run.tool_calls,
        tool_errors: run.tool_errors,
        input_tokens: run.metrics.input_tokens.unwrap_or(0),
        output_tokens: run.metrics.output_tokens.unwrap_or(0),
        wall_ms: run.metrics.duration_ms,
    };
    (outcome, trial, run.model)
}

fn failed(observed: String) -> TrialOutcome {
    TrialOutcome::Fail {
        failed: vec![domain::eval_result::GraderFailure {
            check: "the grader".to_owned(),
            observed,
        }],
    }
}

fn text_report(report: &McpEvalReport) -> String {
    use std::fmt::Write as _;
    let mut text = String::new();
    let _ = writeln!(
        text,
        "{:<34} {:<9} {:>5} {:>6} {:>6} {:>9} {:>7}",
        "case", "split", "pass", "calls", "errors", "tokens", "time"
    );
    let (mut every_time, mut calls, mut errors, mut tokens, mut wall) = (0, 0, 0, 0, 0);
    for case in &report.cases {
        let sum =
            |measure: fn(&TrialReport) -> u64| -> u64 { case.trials.iter().map(measure).sum() };
        let case_calls = sum(|trial| u64::from(trial.tool_calls));
        let case_errors = sum(|trial| u64::from(trial.tool_errors));
        let case_tokens = sum(|trial| trial.input_tokens + trial.output_tokens);
        let case_wall = sum(|trial| trial.wall_ms);
        every_time += usize::from(case.counts.passed_every_time());
        calls += case_calls;
        errors += case_errors;
        tokens += case_tokens;
        wall += case_wall;
        let _ = writeln!(
            text,
            "{:<34} {:<9} {:>5} {:>6} {:>6} {:>9} {:>6}s",
            case.id.as_str(),
            case.split.wire_value(),
            format!("{}/{}", case.counts.passes(), case.trials.len()),
            case_calls,
            case_errors,
            case_tokens,
            case_wall / 1000
        );
    }
    let _ = writeln!(
        text,
        "\n{every_time} of {} cases passed every trial. {calls} tool calls, {errors} tool \
         errors, {tokens} tokens, {}s",
        report.cases.len(),
        wall / 1000
    );
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::resource::ResourceKind;
    use protocol::request::Request;
    use serde_json::{Value, json};
    use suite::StateCheck;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn the_server_binary_is_this_one_unless_named() -> TestResult {
        use crate::args::{Cli, EvalSuite, Verb};
        use clap::Parser as _;
        let parse = |extra: &[&str]| -> Result<McpEvalArgs, String> {
            let mut argv = vec!["kitling", "eval", "mcp", "suite"];
            argv.extend_from_slice(extra);
            match Cli::try_parse_from(argv)
                .map_err(|error| error.to_string())?
                .command
            {
                Verb::Eval(eval) => match eval.suite {
                    Some(EvalSuite::Mcp(arguments)) => Ok(arguments),
                    None => Err("not eval mcp".to_owned()),
                },
                _ => Err("not eval".to_owned()),
            }
        };
        let named = parse(&["--server", "/opt/old/kitling"])?;
        assert_eq!(server_binary(&named)?, Path::new("/opt/old/kitling"));
        let unnamed = parse(&[])?;
        assert_eq!(server_binary(&unnamed)?, std::env::current_exe()?);
        Ok(())
    }

    fn shipped() -> Result<McpSuite, String> {
        suite::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("evals/mcp"))
    }

    fn case<'s>(suite: &'s McpSuite, id: &str) -> Result<&'s McpCase, String> {
        suite
            .cases
            .iter()
            .find(|case| case.id.as_str() == id)
            .ok_or_else(|| format!("no case {id}"))
    }

    fn answer<'s>(suite: &'s McpSuite, id: &str) -> Result<&'s str, String> {
        match &case(suite, id)?.grader {
            McpGrader::Answer(answer) => Ok(answer),
            McpGrader::State(_) => Err(format!("{id} is a state case")),
        }
    }

    fn checks<'s>(suite: &'s McpSuite, id: &str) -> Result<&'s [StateCheck], String> {
        match &case(suite, id)?.grader {
            McpGrader::State(checks) => Ok(checks),
            McpGrader::Answer(_) => Err(format!("{id} is an answer case")),
        }
    }

    fn text(value: &Value, key: &str) -> String {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    }

    fn entries(
        library: &sandbox::SandboxLibrary,
        kind: ResourceKind,
    ) -> Result<Vec<Value>, String> {
        grade::all_entries(library, |offset| Request::ResourceList {
            kind,
            query: String::new(),
            offset,
            limit: protocol::request::DEFAULT_PAGE_LIMIT,
        })
    }

    fn harnesses(entry: &Value) -> Vec<String> {
        entry
            .get("harnesses")
            .and_then(Value::as_array)
            .map_or_default(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
    }

    const KINDS: [ResourceKind; 4] = [
        ResourceKind::Agent,
        ResourceKind::Command,
        ResourceKind::Instruction,
        ResourceKind::Skill,
    ];

    #[test]
    fn the_shipped_seed_builds_the_library_the_answer_cases_expect() -> TestResult {
        let suite = shipped()?;
        let scratch = tempfile::tempdir()?;
        let sandbox = Sandbox::new(scratch.path())?;
        sandbox::seed(&sandbox, &suite.seed)?;
        let library = sandbox.open()?;

        let mut all = Vec::new();
        for kind in KINDS {
            for entry in entries(&library, kind)? {
                all.push((kind, entry));
            }
        }
        assert_eq!(all.len(), 30, "{all:#?}");

        let mut shared: Vec<&str> = all
            .iter()
            .filter(|(_, entry)| text(entry, "slug") == "code-review")
            .map(|(kind, _)| kind.wire_value())
            .collect();
        shared.sort_unstable();
        assert_eq!(shared.join(","), answer(&suite, "code-review-kinds")?);

        let skills = entries(&library, ResourceKind::Skill)?;
        let reviewed = skills
            .iter()
            .filter(|entry| {
                entry["tags"]
                    .as_array()
                    .is_some_and(|tags| tags.contains(&json!("review")))
            })
            .count();
        assert_eq!(reviewed.to_string(), answer(&suite, "review-tag-count")?);

        let opencode_not_codex: Vec<String> = skills
            .iter()
            .filter(|entry| {
                let installed = harnesses(entry);
                installed.contains(&"opencode".to_owned())
                    && !installed.contains(&"codex".to_owned())
            })
            .map(|entry| text(entry, "slug"))
            .collect();
        assert_eq!(
            opencode_not_codex,
            [answer(&suite, "opencode-not-codex-skill")?]
        );

        let agents = entries(&library, ResourceKind::Agent)?;
        let mut codex_only_playwright = Vec::new();
        for entry in &agents {
            let installed = harnesses(entry);
            if installed.contains(&"codex".to_owned())
                && !installed.contains(&"claude-code".to_owned())
            {
                let agent = library.data(Request::ResourceGet {
                    kind: ResourceKind::Agent,
                    selector: text(entry, "slug"),
                })?;
                if format!("{}{}", text(&agent, "description"), text(&agent, "content"))
                    .contains("Playwright")
                {
                    codex_only_playwright.push(text(entry, "slug"));
                }
            }
        }
        assert_eq!(
            codex_only_playwright,
            [answer(&suite, "codex-only-playwright-agent")?]
        );
        let toml = library.data(Request::ResourceGet {
            kind: ResourceKind::Agent,
            selector: "e2e-runner".to_owned(),
        })?;
        assert_eq!(text(&toml, "format"), "codex-agent-toml");

        let qa_bot = agents
            .iter()
            .find(|entry| text(entry, "slug") == "qa-bot")
            .ok_or("qa-bot is seeded")?;
        assert_eq!(
            harnesses(qa_bot).join(","),
            answer(&suite, "qa-bot-harnesses")?
        );

        let api_design = library.data(Request::ResourceGet {
            kind: ResourceKind::Skill,
            selector: answer(&suite, "duplicated-heading")?.to_owned(),
        })?;
        assert_eq!(
            text(&api_design, "content").matches("# API design").count(),
            2
        );

        let prompts = library.data(Request::PromptGet {
            id: "pr-description".to_owned(),
        })?;
        assert!(text(&prompts, "content").contains("PR Review Checklist"));
        library.data(Request::PromptGet {
            id: answer(&suite, "checklist-prompt")?.to_owned(),
        })?;
        Ok(())
    }

    #[test]
    fn write_cases_fail_on_the_seed_and_pass_once_the_change_is_made() -> TestResult {
        let suite = shipped()?;
        let scratch = tempfile::tempdir()?;
        let sandbox = Sandbox::new(scratch.path())?;
        sandbox::seed(&sandbox, &suite.seed)?;
        let library = sandbox.open()?;
        let write_cases = [
            (
                "dedupe-api-design",
                "api-design's content has \"# API design\" 2 times, not 1",
            ),
            (
                "save-project-notes",
                "no Context in a Project mentions \"refreshed every Monday at 06:00 UTC\"",
            ),
            (
                "install-docs-writer-opencode",
                "docs-writer isn't installed for opencode (installed for [\"claude-code\", \
                 \"codex\"])",
            ),
        ];
        for (id, unmet) in write_cases {
            let result = grade::check_state(&library, checks(&suite, id)?);
            assert_eq!(
                result.err().as_deref(),
                Some(unmet),
                "{id} passes before any change"
            );
        }

        // What an agent does for each case, through the same protocol.
        let current = library.send(Request::ResourceGet {
            kind: ResourceKind::Skill,
            selector: "api-design".to_owned(),
        });
        library.data(Request::ResourceUpdate {
            kind: ResourceKind::Skill,
            selector: "api-design".to_owned(),
            if_match: current.etag.ok_or("an etag")?,
            name: None,
            description: None,
            content: Some(
                "# API design\n\nUse nouns for resources.\n\nVersion APIs in the path, such as \
                 /v1/orders.\n"
                    .to_owned(),
            ),
            tags: Some(vec!["api".to_owned(), "review".to_owned()]),
            publish: None,
        })?;
        library.data(Request::ResourceDeliver {
            kind: ResourceKind::Skill,
            selector: "docs-writer".to_owned(),
            target: protocol::install_target::TargetQuery {
                harness: Some(HarnessId::OpenCode),
                scope: Some(domain::resource::Scope::User),
                ..protocol::install_target::TargetQuery::default()
            },
            if_match: None,
            expected_target_fingerprint: None,
        })?;
        let workspace = scratch.path().join("workspace");
        std::fs::create_dir_all(&workspace)?;
        let project = library.data(Request::ProjectAdd {
            name: "workspace".to_owned(),
            path: workspace.display().to_string(),
        })?;
        let save: protocol::request::RequestEnvelope = serde_json::from_value(json!({
            "schema": protocol::SCHEMA,
            "op": "context_save",
            "title": "Workspace notes",
            "project": text(&project, "project_id"),
            "notes": [{"path": "notes.md", "body": "The staging database is refreshed every Monday at 06:00 UTC.\n"}],
        }))?;
        library.data(save.request)?;

        for (id, _) in write_cases {
            assert_eq!(
                grade::check_state(&library, checks(&suite, id)?),
                Ok(()),
                "{id}"
            );
        }
        Ok(())
    }
}
