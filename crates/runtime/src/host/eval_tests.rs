//! The eval loop on the protocol (docs/mcp-agent-ux-plan.md, Phase 5) against a real Library
//! and a stand-in `claude` script: no real harness, no network, and no timer. A run that must
//! still be going when the test acts blocks its stand-in on a named pipe the test opens.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::TimeZone as _;
use domain::eval_run::{EvalRunId, EvalTrigger};
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};
use domain::inputs::CreateResourceInput;
use domain::resource::{InvocationPolicy, ResourceKind};
use engine::commands::{CommandResult, LibraryCommand};
use engine::mutations::{LibraryMutation, MutationOutcome};
use eval_runner::probe::HarnessSetup;
use harnesses::{configuration::HarnessConfiguration, inventory::HarnessEnvironment};
use protocol::evals::{
    EvalCaseInput, EvalCaseKind, EvalFileCheckDto, EvalFixtureDto, EvalRunFields,
};
use protocol::request::{Request, RequestEnvelope};
use protocol::response::{ErrorCode, Response};
use serde_json::{Value, json};
use storage::library_location::resolve_library_location;
use tempfile::TempDir;

use super::{Host, LaneDriver, TRANSCRIPTS_OFF};
use crate::evals::EvalEnvironment;
use crate::library::LibraryRuntime;
use crate::preferences::eval_setup::{EvalModel, EvalSetup};
use crate::preferences::{
    AgentEvalBudget, AgentEvalPolicy, AgentEvalSettings, AgentTranscriptPolicy, AgentWritePolicy,
    SpendLimit,
};

/// Evals set up in Claude Code on sonnet, drafted and judged on opus.
fn eval_setup() -> EvalSetup {
    let model = |value: &str| EvalModel::new(value).unwrap_or_else(|error| panic!("{error}"));
    EvalSetup::new(
        std::collections::BTreeMap::from([(HarnessId::ClaudeCode, model("sonnet"))]),
        model("opus"),
    )
    .unwrap_or_else(|error| panic!("{error}"))
}

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const INIT: &str = r#"{"type":"system","subtype":"init","model":"claude-haiku-4-5"}"#;
const RESULT: &str = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","usage":{"input_tokens":10,"output_tokens":5}}"#;
const LOAD: &str = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Skill","input":{"skill":"kitling:haiku-writer"}}]}}"#;

const CLAUDE: &str = "agent:claude-code";
const CODEX: &str = "agent:codex";

/// The held-out case's prompt: no agent-visible reply may contain it, nor its id.
const SECRET: &str = "SECRET held-out haiku about the moon";

struct Fixture {
    folder: TempDir,
    runtime: Arc<LibraryRuntime>,
    resource_id: ResourceId,
    /// The published version: the skill with one tuning and one held-out case.
    published: RevisionId,
}

fn settings(transcripts: bool) -> AgentEvalSettings {
    AgentEvalSettings {
        evals: AgentEvalPolicy::On,
        transcripts: if transcripts {
            AgentTranscriptPolicy::On
        } else {
            AgentTranscriptPolicy::Off
        },
        budget: AgentEvalBudget::DEFAULT,
    }
}

fn generation(runtime: &LibraryRuntime) -> TestResult<engine::ids::Generation> {
    Ok(runtime.coordinator().current_generation()?)
}

fn execute(runtime: &LibraryRuntime, command: LibraryCommand) -> TestResult<CommandResult> {
    Ok(runtime.execute(command).map_err(|failure| failure.detail)?)
}

const LOADS: &[u8] = b"---\ntype: tool_used\ntool: Skill\n---\n";

/// The skill `haiku-writer` with `cases` (folder, prompt) as its suite; a prompt starting with
/// `---` carries its own frontmatter.
fn library(cases: &[(&str, &str)]) -> TestResult<Fixture> {
    let folder = TempDir::new()?;
    let root = folder.path().join("library");
    let home = folder.path().join("home");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(&home)?;
    let runtime = Arc::new(LibraryRuntime::open(
        resolve_library_location(&root)?,
        HarnessConfiguration::default(),
        HarnessEnvironment::for_home(&home),
    )?);
    let CommandResult::Mutation {
        outcome: MutationOutcome::Resource { resource_id },
        ..
    } = execute(
        &runtime,
        LibraryCommand::Mutate {
            generation: generation(&runtime)?,
            mutation: LibraryMutation::CreateResource {
                input: CreateResourceInput {
                    name: "haiku-writer".to_owned(),
                    description: "Writes haiku in 5-7-5 form. Use when the user asks for a haiku."
                        .to_owned(),
                    kind: ResourceKind::Skill,
                    content: "# Haiku\n".to_owned(),
                    tags: Vec::new(),
                    invocation_policy: InvocationPolicy::default(),
                },
                project_id: None,
                idempotency_key: None,
            },
        },
    )?
    else {
        return Err("the create answered with another result".into());
    };
    let CommandResult::Resource { detail } = execute(
        &runtime,
        LibraryCommand::ReadResource {
            generation: generation(&runtime)?,
            resource_id: resource_id.clone(),
        },
    )?
    else {
        return Err("the read answered with another result".into());
    };
    let mut published = detail.head_revision_id.clone();
    if !cases.is_empty() {
        let mut files = Vec::new();
        for (case, prompt) in cases {
            files.push((
                format!("evals/{case}/prompt.md"),
                prompt.as_bytes().to_vec(),
            ));
            files.push((format!("evals/{case}/graders/loads.md"), LOADS.to_vec()));
        }
        published = save_suite(&runtime, &resource_id, files, &published)?;
    }
    Ok(Fixture {
        folder,
        runtime,
        resource_id,
        published,
    })
}

fn save_suite(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
    files: Vec<(String, Vec<u8>)>,
    head: &RevisionId,
) -> TestResult<RevisionId> {
    let CommandResult::Mutation {
        outcome: MutationOutcome::ResourceCommitted {
            head_revision_id, ..
        },
        ..
    } = execute(
        runtime,
        LibraryCommand::Mutate {
            generation: generation(runtime)?,
            mutation: LibraryMutation::SaveEvalSuite {
                resource_id: resource_id.clone(),
                files,
                expected_head_revision_id: head.clone(),
            },
        },
    )?
    else {
        return Err("the save answered with another result".into());
    };
    Ok(*head_revision_id)
}

/// One tuning case and one held-out case.
fn sealed_library() -> TestResult<Fixture> {
    library(&[
        ("asks", "Write a haiku about rain."),
        ("moon", &format!("---\nsplit: held-out\n---\n{SECRET}")),
    ])
}

/// A stand-in `claude` that runs `body`.
fn fake_claude(folder: &Path, body: &str) -> TestResult<HarnessSetup> {
    let script = folder.join("fake-claude");
    fs::write(&script, format!("#!/bin/sh\n{body}\n"))?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    let spec = harnesses::spec::spec(HarnessId::ClaudeCode)
        .headless
        .as_ref()
        .ok_or("Claude Code has a headless spec")?;
    Ok(HarnessSetup {
        harness: HarnessId::ClaudeCode,
        spec,
        command: script,
        version: "2.1.330".to_owned(),
        user_configuration: None,
    })
}

fn printing(lines: &[&str]) -> String {
    lines
        .iter()
        .map(|line| format!("printf '%s\\n' '{line}'"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A named pipe: a stand-in that writes to it waits until the test reads, with no timer.
fn pipe(folder: &Path) -> TestResult<PathBuf> {
    let path = folder.join("started");
    let made = std::process::Command::new("mkfifo").arg(&path).status()?;
    if !made.success() {
        return Err("mkfifo failed".into());
    }
    Ok(path)
}

/// 2026-11-23 12:00 UTC: every spend in these tests lands on one day.
fn noon() -> chrono::DateTime<chrono::FixedOffset> {
    chrono::FixedOffset::east_opt(0)
        .and_then(|utc| utc.with_ymd_and_hms(2026, 11, 23, 12, 0, 0).single())
        .unwrap_or_else(|| panic!("a valid time"))
}

/// A host that runs trials with the stand-in `body` as Claude Code, under `settings`.
fn host(fixture: &Fixture, body: &str, settings: AgentEvalSettings) -> TestResult<Host> {
    let setup = fake_claude(fixture.folder.path(), body)?;
    Ok(Host::new(Arc::clone(&fixture.runtime), LaneDriver::Inline)
        .with_policy(|| AgentWritePolicy::On)
        .with_eval_settings(move || settings)
        .with_eval_setup(|| Some(eval_setup()))
        .with_eval_environment(EvalEnvironment::with_harnesses(
            vec![setup],
            fixture.folder.path().join("scratch"),
        ))
        .with_clock(noon))
}

fn send(host: &Host, actor: &str, request: Request) -> Response {
    host.handle(RequestEnvelope {
        actor: Some(actor.to_owned()),
        ..RequestEnvelope::new(request)
    })
}

fn ok(response: Response) -> TestResult<Value> {
    if response.ok {
        Ok(response.data.unwrap_or_default())
    } else {
        Err(format!("{:?}", response.error).into())
    }
}

fn code(response: &Response) -> Option<ErrorCode> {
    response.error.as_ref().map(|error| error.code)
}

fn run_fields(revision_id: Option<&str>) -> EvalRunFields {
    EvalRunFields {
        skill: "haiku-writer".to_owned(),
        revision_id: revision_id.map(str::to_owned),
        harnesses: vec![HarnessId::ClaudeCode],
        cases: Vec::new(),
        trials: Some(1),
    }
}

/// Saves an unpublished version of the skill as `actor` and returns its revision id.
fn attempt(host: &Host, actor: &str) -> TestResult<String> {
    attempt_saying(host, actor, "# Haiku\n\nCount the syllables.\n")
}

/// Saves an unpublished version of the skill whose `SKILL.md` body is `content`.
fn attempt_saying(host: &Host, actor: &str, content: &str) -> TestResult<String> {
    let read = send(
        host,
        actor,
        Request::ResourceGet {
            kind: ResourceKind::Skill,
            selector: "haiku-writer".to_owned(),
        },
    );
    let etag = read.etag.ok_or("an etag")?;
    let saved = ok(send(
        host,
        actor,
        Request::ResourceUpdate {
            kind: ResourceKind::Skill,
            selector: "haiku-writer".to_owned(),
            if_match: etag,
            name: None,
            description: None,
            content: Some(content.to_owned()),
            tags: None,
            publish: Some(false),
        },
    ))?;
    Ok(saved["revision_id"]
        .as_str()
        .ok_or("a revision id")?
        .to_owned())
}

fn start(host: &Host, actor: &str, revision_id: Option<&str>) -> TestResult<String> {
    let started = ok(send(
        host,
        actor,
        Request::EvalStart(run_fields(revision_id)),
    ))?;
    Ok(started["run_id"].as_str().ok_or("a run id")?.to_owned())
}

fn status(
    host: &Host,
    actor: &str,
    run_id: &str,
    wait_seconds: u32,
    after: Option<u64>,
) -> Response {
    send(
        host,
        actor,
        Request::EvalStatus {
            run_id: run_id.to_owned(),
            wait_seconds,
            after,
        },
    )
}

fn results(host: &Host, actor: &str, run_id: &str, detailed: bool) -> TestResult<Value> {
    ok(send(
        host,
        actor,
        Request::EvalResults {
            run_id: Some(run_id.to_owned()),
            skill: None,
            detailed,
        },
    ))
}

/// The loop an agent runs: an attempt runs against the published version on the published
/// suite, the status long-poll returns once it finishes, the result leads with the verdict and
/// check, the run is recorded as the agent's, and its spend is in today's ledger.
#[test]
fn an_attempt_runs_against_the_published_version_and_its_spend_is_recorded() -> TestResult {
    let fixture = sealed_library()?;
    let host = host(&fixture, &printing(&[INIT, LOAD, RESULT]), settings(true))?;
    let attempt = attempt(&host, CLAUDE)?;

    let plan = ok(send(
        &host,
        CLAUDE,
        Request::EvalPlan(run_fields(Some(&attempt))),
    ))?;
    assert_eq!(
        plan["cases"],
        json!({ "tuning": 1, "held_out": 1 }),
        "{plan}"
    );
    assert_eq!(plan["first_pass_trials"], 4, "two cases, two versions");
    assert_eq!(plan["baseline_revision_id"], fixture.published.as_str());
    assert_eq!(plan["estimate"]["tokens"], 4 * 30_000);
    assert_eq!(plan["fits_budget"], true);
    // The desktop counts the same start from the overview card alone, without probing.
    let overview = crate::evals::read_overview(
        &fixture.runtime,
        &std::collections::BTreeMap::new(),
        &engine::eval_reuse::RunContext::default(),
        0,
    )?;
    let card = &overview.skills[0];
    let same_start = engine::eval_checks::EvalRunStart {
        resource_id: fixture.resource_id.clone(),
        head: RevisionId::try_new(attempt.clone())?,
        baseline: Some(fixture.published.clone()),
        harnesses: vec![HarnessId::ClaudeCode],
        uplift: false,
        depth: engine::eval_run::RunDepth::QuickCheck,
        trigger: EvalTrigger::Agent,
        cases: Vec::new(),
        subject: engine::eval_checks::RunSubject::Head,
        cells: engine::eval_run::RunCells::All,
        models: domain::eval_suite::ModelPins::default(),
        stored: engine::eval_checks::StoredResults::Reuse,
    };
    let desktop = engine::eval_estimate::PlannedWork::of_start(
        &same_start,
        &card.cases,
        &std::collections::BTreeMap::new(),
    );
    assert_eq!(plan["first_pass_trials"], desktop.trials());

    let run_id = start(&host, CLAUDE, Some(&attempt))?;
    let finished = ok(status(&host, CLAUDE, &run_id, 50, None))?;
    assert_eq!(finished["state"], "done", "{finished}");
    assert_eq!(finished["finished"]["trials"], 4);
    assert_eq!(finished["progress"], "trial 4 of 4 · Claude Code");
    // The times a tasks client reads (`createdAt`, `lastUpdatedAt`), in RFC 3339 UTC.
    let started_at = finished["started_at"].as_str().ok_or("started_at")?;
    let updated_at = finished["updated_at"].as_str().ok_or("updated_at")?;
    assert!(
        started_at.ends_with('Z') && started_at.len() == 24,
        "{finished}"
    );
    assert!(started_at <= updated_at, "{finished}");

    let result = results(&host, CLAUDE, &run_id, false)?;
    assert_eq!(result["verdict"], "same", "{result}");
    assert_eq!(result["check"], "no_regression");
    assert_eq!(result["revision_id"], attempt.as_str());
    assert_eq!(result["baseline_revision_id"], fixture.published.as_str());
    assert_eq!(result["suite_changed"], false);
    assert_eq!(
        result["cases"],
        json!([{
            "case_id": "asks",
            "kind": "should_load",
            "harness": "claude-code",
            "baseline": "1 of 1",
            "candidate": "1 of 1",
            "change": "unchanged",
        }])
    );
    assert_eq!(
        result["held_out"],
        json!({ "cases": 1, "baseline": "1 of 1", "candidate": "1 of 1", "verdict": "same" })
    );

    let CommandResult::EvalRuns { runs } = execute(
        &fixture.runtime,
        LibraryCommand::ReadEvalRuns {
            generation: generation(&fixture.runtime)?,
            resource_id: Some(fixture.resource_id.clone()),
            limit: 10,
        },
    )?
    else {
        return Err("the read answered with another result".into());
    };
    assert_eq!(
        runs.iter()
            .map(|run| (run.trigger, run.started_by.as_deref()))
            .collect::<Vec<_>>(),
        [(EvalTrigger::Agent, Some(CLAUDE))]
    );
    Ok(())
}

/// A second attempt reuses the published version's trials from the first run instead of
/// running them again; its result still compares with them, in this session and another.
#[test]
fn a_result_compares_with_a_baseline_the_run_reused() -> TestResult {
    // The skill loads in a message that reports its tokens; the trial stops there, before the
    // result, and still records them (10 in, 5 out).
    const LOAD_COUNTED: &str = r#"{"type":"assistant","message":{"id":"msg_1","content":[{"type":"tool_use","id":"t1","name":"Skill","input":{"skill":"kitling:haiku-writer"}}],"usage":{"input_tokens":10,"output_tokens":5}}}"#;
    let fixture = sealed_library()?;
    let host = host(
        &fixture,
        &printing(&[INIT, LOAD_COUNTED, RESULT]),
        settings(true),
    )?;
    let first = attempt(&host, CLAUDE)?;
    let first_run = start(&host, CLAUDE, Some(&first))?;
    ok(status(&host, CLAUDE, &first_run, 50, None))?;

    let second = attempt_saying(&host, CLAUDE, "# Haiku\n\nCount syllables twice.\n")?;
    let plan = ok(send(
        &host,
        CLAUDE,
        Request::EvalPlan(run_fields(Some(&second))),
    ))?;
    assert_eq!(
        plan["first_pass_trials"], 2,
        "only the new version runs: {plan}"
    );
    let run_id = start(&host, CLAUDE, Some(&second))?;
    let finished = ok(status(&host, CLAUDE, &run_id, 50, None))?;
    assert_eq!(finished["finished"]["trials"], 2, "{finished}");

    let expect = |result: &Value| -> TestResult {
        assert_eq!(result["verdict"], "same", "{result}");
        assert_eq!(result["check"], "no_regression");
        assert_eq!(result["revision_id"], second.as_str());
        assert_eq!(result["baseline_revision_id"], fixture.published.as_str());
        assert_eq!(
            result["cases"],
            json!([{
                "case_id": "asks",
                "kind": "should_load",
                "harness": "claude-code",
                "baseline": "1 of 1",
                "candidate": "1 of 1",
                "change": "unchanged",
            }])
        );
        assert_eq!(result["held_out"]["baseline"], "1 of 1");
        assert_eq!(
            result["spend"]["run_tokens"], 30,
            "the run spent only its own 2 trials' tokens, not the reused ones': {result}"
        );
        Ok(())
    };
    expect(&results(&host, CLAUDE, &run_id, false)?)?;
    // Another session reads the run from the Library alone.
    let other = self::host(&fixture, "", settings(true))?;
    expect(&results(&other, CLAUDE, &run_id, false)?)?;
    Ok(())
}

/// What a finished run's trials report is in the day's ledger by the time its status says it
/// finished, and `status` and the result report it.
#[test]
fn a_finished_runs_spend_counts_against_the_day() -> TestResult {
    let fixture = sealed_library()?;
    // A trial that never loads the skill reads the harness's closing usage: 15 tokens.
    let host = host(&fixture, &printing(&[INIT, RESULT]), settings(false))?;
    let run_id = start(&host, CLAUDE, None)?;
    ok(status(&host, CLAUDE, &run_id, 50, None))?;
    assert_eq!(
        crate::agent_spend::spent_today(&fixture.runtime, &noon())?.tokens,
        2 * 15
    );
    let result = results(&host, CLAUDE, &run_id, false)?;
    assert_eq!(
        result["spend"],
        json!({
            "run_tokens": 30,
            "spent_today_tokens": 30,
            "remaining_today_tokens": AgentEvalBudget::DEFAULT.per_day.tokens - 30,
        })
    );
    let library = ok(send(&host, CLAUDE, Request::Status))?;
    assert_eq!(library["agent_evals"]["spent_today"]["tokens"], 30);
    Ok(())
}

/// No reply to an agent names a held-out case: not the result (even detailed, with
/// transcripts on), not a trial, not the suite. It counts toward the verdict only.
#[test]
fn held_out_cases_never_reach_an_agent() -> TestResult {
    let fixture = sealed_library()?;
    let host = host(&fixture, &printing(&[INIT, RESULT]), settings(true))?;
    let run_id = start(&host, CLAUDE, None)?;
    ok(status(&host, CLAUDE, &run_id, 50, None))?;

    let concise = results(&host, CLAUDE, &run_id, false)?;
    let detailed = results(&host, CLAUDE, &run_id, true)?;
    assert_eq!(detailed["held_out"]["cases"], 1, "{detailed}");
    assert_eq!(detailed["held_out"]["candidate"], "0 of 1");
    let tuning_trial = Request::EvalTrial {
        run_id: run_id.clone(),
        trial_id: "claude-code/asks/c1".to_owned(),
        offset: 0,
    };
    let tuning = ok(send(&host, CLAUDE, tuning_trial))?;
    assert!(
        tuning["text"]
            .as_str()
            .is_some_and(|text| text.contains("init")),
        "{tuning}"
    );
    let held_trial = send(
        &host,
        CLAUDE,
        Request::EvalTrial {
            run_id,
            trial_id: "claude-code/moon/c1".to_owned(),
            offset: 0,
        },
    );
    assert_eq!(
        code(&held_trial),
        Some(ErrorCode::NotFound),
        "{held_trial:?}"
    );
    let suite = ok(send(
        &host,
        CLAUDE,
        Request::EvalSuiteGet {
            skill: "haiku-writer".to_owned(),
        },
    ))?;
    assert_eq!(suite["held_out_count"], 1);
    assert_eq!(
        suite["cases"],
        json!([{
            "id": "asks",
            "kind": "should_load",
            "prompt": "Write a haiku about rain.",
            "graders": ["the skill loads"],
            "added_by_you": false,
        }])
    );
    for reply in [
        &concise,
        &detailed,
        &tuning,
        &suite,
        &serde_json::to_value(&held_trial)?,
    ] {
        let text = reply.to_string();
        assert!(
            !text.contains("moon") && !text.contains("SECRET"),
            "a held-out case reached the agent: {text}"
        );
    }

    // The user (here the command line) sees every case.
    let mine = ok(send(
        &host,
        "cli:terminal",
        Request::EvalSuiteGet {
            skill: "haiku-writer".to_owned(),
        },
    ))?;
    assert!(mine.to_string().contains(SECRET), "{mine}");
    Ok(())
}

/// With "Agents can read eval transcripts" off, a detailed result has grader reasons and no
/// transcript text, and `eval_trial` is refused naming the setting; with it on, a failing
/// tuning trial carries an excerpt.
#[test]
fn transcripts_reach_an_agent_only_with_their_setting() -> TestResult {
    let fixture = sealed_library()?;
    let off = host(&fixture, &printing(&[INIT, RESULT]), settings(false))?;
    let run_id = start(&off, CLAUDE, None)?;
    ok(status(&off, CLAUDE, &run_id, 50, None))?;

    let result = results(&off, CLAUDE, &run_id, true)?;
    let failing = &result["cases"][0]["failing"][0];
    assert_eq!(failing["trial_id"], "claude-code/asks/c1", "{result}");
    assert_eq!(failing["failed"][0]["grader"], "the skill loads");
    assert!(failing.get("excerpt").is_none(), "{failing}");
    assert!(
        result["notes"]
            .as_array()
            .is_some_and(|notes| notes.contains(&json!(TRANSCRIPTS_OFF))),
        "{result}"
    );
    let refused = send(
        &off,
        CLAUDE,
        Request::EvalTrial {
            run_id: run_id.clone(),
            trial_id: "claude-code/asks/c1".to_owned(),
            offset: 0,
        },
    );
    assert_eq!(code(&refused), Some(ErrorCode::ApprovalDenied));
    assert_eq!(
        refused.error.map(|error| error.message).as_deref(),
        Some(TRANSCRIPTS_OFF)
    );

    let on = off.with_eval_settings(|| settings(true));
    let result = results(&on, CLAUDE, &run_id, true)?;
    let excerpt = result["cases"][0]["failing"][0]["excerpt"]
        .as_str()
        .ok_or("an excerpt")?;
    assert!(excerpt.contains("\"result\""), "{excerpt}");
    let concise = results(&on, CLAUDE, &run_id, false)?;
    assert!(
        concise["cases"][0]["failing"][0].get("excerpt").is_none(),
        "concise results never carry transcript text"
    );
    Ok(())
}

/// Spending needs "Agents can run evals" and fits the budget: off, starting, drafting and
/// stopping are refused naming the setting; over the day's budget, a start waits for the user.
#[test]
fn spending_needs_evals_on_and_room_in_the_budget() -> TestResult {
    let fixture = sealed_library()?;
    let off = host(
        &fixture,
        &printing(&[INIT, LOAD, RESULT]),
        AgentEvalSettings::default(),
    )?;
    for request in [
        Request::EvalStart(run_fields(None)),
        Request::EvalCasesDraft {
            skill: "haiku-writer".to_owned(),
        },
        Request::EvalCancel {
            run_id: "run-1".to_owned(),
        },
    ] {
        let refused = send(&off, CLAUDE, request);
        assert_eq!(
            code(&refused),
            Some(ErrorCode::ApprovalDenied),
            "{refused:?}"
        );
        assert_eq!(
            refused.error.map(|error| error.message).as_deref(),
            Some(super::EVALS_OFF)
        );
    }
    // A plan is a read: it still answers.
    assert!(send(&off, CLAUDE, Request::EvalPlan(run_fields(None))).ok);

    let tight = AgentEvalSettings {
        budget: AgentEvalBudget {
            per_run: SpendLimit {
                tokens: 1_000_000,
                usd_cents: None,
            },
            per_day: SpendLimit {
                tokens: 50_000,
                usd_cents: None,
            },
        },
        ..settings(false)
    };
    let tight = off.with_eval_settings(move || tight);
    let waiting = send(&tight, CLAUDE, Request::EvalStart(run_fields(None)));
    assert_eq!(
        code(&waiting),
        Some(ErrorCode::ApprovalRequired),
        "{waiting:?}"
    );
    let entry = &waiting.data.as_ref().ok_or("data")?["waiting_for_you"][0];
    assert_eq!(entry["kind"], "eval_budget");
    assert_eq!(entry["limit"], "per_day");
    assert_eq!(entry["url"], "kitling://approval/eval-budget");
    assert_eq!(entry["estimate_tokens"], 2 * 30_000);
    assert_eq!(fixture.runtime.scheduler().eval_lane().running(), None);
    Ok(())
}

/// A run lives in the host, so a later request (another MCP process) finds it; while it holds
/// the lane, another agent's start is `busy` naming whose run of what and how far, and only
/// the agent that started it may stop it.
#[test]
fn a_run_is_found_from_another_session_and_only_its_starter_stops_it() -> TestResult {
    let fixture = sealed_library()?;
    let started = pipe(fixture.folder.path())?;
    let body = format!(
        "{}\necho started > '{}'\nsleep 30",
        printing(&[INIT]),
        started.display()
    );
    let host = host(&fixture, &body, settings(false))?;
    let run_id = start(&host, CLAUDE, None)?;
    assert_eq!(fs::read_to_string(&started)?, "started\n");

    // A new session as the same agent: the run is there, on its first trial.
    let going = ok(status(&host, CLAUDE, &run_id, 50, Some(0)))?;
    assert_eq!(going["state"], "running", "{going}");
    assert_eq!(going["progress"], "trial 1 of 2 · Claude Code");
    assert_eq!(going["started_by"], CLAUDE);

    let busy = send(&host, CODEX, Request::EvalStart(run_fields(None)));
    assert_eq!(code(&busy), Some(ErrorCode::Busy), "{busy:?}");
    assert_eq!(
        busy.error.as_ref().map(|error| error.message.as_str()),
        Some(
            "claude-code's eval run of haiku-writer is going (trial 1 of 2); one run goes at a \
             time, so wait for it to finish and try again"
        )
    );
    assert!(
        busy.data
            .as_ref()
            .is_some_and(|data| data["running"].get("run_id").is_none()),
        "another agent's run id is not handed out: {busy:?}"
    );

    let refused = send(
        &host,
        CODEX,
        Request::EvalCancel {
            run_id: run_id.clone(),
        },
    );
    assert_eq!(
        code(&refused),
        Some(ErrorCode::ApprovalDenied),
        "{refused:?}"
    );
    let still = ok(status(&host, CODEX, &run_id, 0, None))?;
    assert_eq!(still["state"], "running");

    let cancelled = ok(send(
        &host,
        CLAUDE,
        Request::EvalCancel {
            run_id: run_id.clone(),
        },
    ))?;
    assert_eq!(cancelled["cancelling"], true);
    let ended = ok(status(&host, CLAUDE, &run_id, 50, None))?;
    assert_eq!(ended["state"], "cancelled", "{ended}");
    Ok(())
}

/// An agent adds tuning cases and changes or removes its own; the user's cases, held-out cases
/// and new held-out cases wait for the user, and nothing of them is applied.
#[test]
#[allow(clippy::too_many_lines)] // One save per rule, checked in order against one suite.
fn suite_saves_keep_held_out_and_the_users_cases_the_users() -> TestResult {
    let fixture = sealed_library()?;
    let host = host(&fixture, "exit 0", settings(false))?;
    let suite = |actor| {
        ok(send(
            &host,
            actor,
            Request::EvalSuiteGet {
                skill: "haiku-writer".to_owned(),
            },
        ))
    };
    let save = |etag: &Value, cases: Vec<EvalCaseInput>, remove: Vec<&str>| {
        send(
            &host,
            CLAUDE,
            Request::EvalSuiteSave {
                skill: "haiku-writer".to_owned(),
                if_match: etag.as_str().unwrap_or_default().to_owned(),
                cases,
                remove: remove.into_iter().map(str::to_owned).collect(),
            },
        )
    };
    let case = |id: Option<&str>, prompt: &str, held_out| EvalCaseInput {
        id: id.map(str::to_owned),
        prompt: prompt.to_owned(),
        kind: EvalCaseKind::ShouldNotLoad,
        passes_when: None,
        fixtures: Vec::new(),
        checks: Vec::new(),
        held_out,
    };
    let before = suite(CLAUDE)?;
    let added = ok(save(
        &before["etag"],
        vec![
            case(None, "Fix my failing build.", false),
            case(None, "A held-out idea", true),
            case(Some("asks"), "Write a haiku about snow.", false),
        ],
        Vec::new(),
    ))?;
    assert_eq!(added["saved"], true, "{added}");
    assert_eq!(added["added"], json!(["fix-my-failing-build"]));
    assert_eq!(added["changed"], json!([]));
    assert_eq!(
        added["waiting_for_you"].as_array().map(|entries| entries
            .iter()
            .map(|entry| entry["change"].clone())
            .collect::<Vec<_>>()),
        Some(vec![json!("add_held_out"), json!("change")])
    );
    let after = suite(CLAUDE)?;
    assert_eq!(after["etag"], added["etag"]);
    assert_eq!(after["held_out_count"], 1);
    assert_eq!(
        after["cases"].as_array().map(|cases| cases
            .iter()
            .map(|case| (
                case["id"].clone(),
                case["prompt"].clone(),
                case["added_by_you"].clone()
            ))
            .collect::<Vec<_>>()),
        Some(vec![
            (
                json!("asks"),
                json!("Write a haiku about rain."),
                json!(false)
            ),
            (
                json!("fix-my-failing-build"),
                json!("Fix my failing build."),
                json!(true)
            ),
        ])
    );
    assert_eq!(
        crate::agent_spend::spent_today(&fixture.runtime, &noon())?.tokens,
        0,
        "a suite save spends nothing"
    );

    // Its own case it may change and remove; a held-out one is not there to touch.
    let changed = ok(save(
        &after["etag"],
        vec![case(
            Some("fix-my-failing-build"),
            "Fix my failing tests.",
            false,
        )],
        Vec::new(),
    ))?;
    assert_eq!(changed["changed"], json!(["fix-my-failing-build"]));
    let hidden = save(&changed["etag"], Vec::new(), vec!["moon"]);
    assert_eq!(code(&hidden), Some(ErrorCode::NotFound), "{hidden:?}");
    let users = ok(save(&changed["etag"], Vec::new(), vec!["asks"]))?;
    assert_eq!(users["saved"], false);
    assert_eq!(users["waiting_for_you"][0]["change"], "remove");
    let removed = ok(save(
        &changed["etag"],
        Vec::new(),
        vec!["fix-my-failing-build"],
    ))?;
    assert_eq!(removed["removed"], json!(["fix-my-failing-build"]));
    let stale = save(
        &before["etag"],
        vec![case(None, "Late.", false)],
        Vec::new(),
    );
    assert_eq!(code(&stale), Some(ErrorCode::Conflict), "{stale:?}");

    let history = ok(send(
        &host,
        CLAUDE,
        Request::ResourceHistory {
            kind: ResourceKind::Skill,
            selector: "haiku-writer".to_owned(),
            include_unpublished: false,
            limit: 1,
        },
    ))?;
    assert!(
        history.to_string().contains("claude-code"),
        "the suite save is the agent's change: {history}"
    );
    Ok(())
}

/// A suite whose every case an agent wrote, with none held out, runs only once the user holds
/// some cases out; a suite the user wrote without held-out cases runs, and says its verdict is
/// on tuning cases only.
#[test]
fn an_agent_never_runs_a_suite_it_wrote_alone() -> TestResult {
    let fixture = library(&[])?;
    let host = host(&fixture, &printing(&[INIT, LOAD, RESULT]), settings(false))?;
    let empty = ok(send(
        &host,
        CLAUDE,
        Request::EvalSuiteGet {
            skill: "haiku-writer".to_owned(),
        },
    ))?;
    let saved = ok(send(
        &host,
        CLAUDE,
        Request::EvalSuiteSave {
            skill: "haiku-writer".to_owned(),
            if_match: empty["etag"].as_str().unwrap_or_default().to_owned(),
            cases: vec![EvalCaseInput {
                id: None,
                prompt: "Write a haiku.".to_owned(),
                kind: EvalCaseKind::ShouldLoad,
                passes_when: None,
                fixtures: Vec::new(),
                checks: Vec::new(),
                held_out: false,
            }],
            remove: Vec::new(),
        },
    ))?;
    assert_eq!(
        saved["waiting_for_you"][0]["kind"], "eval_held_out",
        "{saved}"
    );
    // Holding cases out has no place in the app yet, so there is no link to open.
    assert_eq!(saved["waiting_for_you"][0].get("url"), None, "{saved}");
    let refused = send(&host, CLAUDE, Request::EvalStart(run_fields(None)));
    assert_eq!(
        code(&refused),
        Some(ErrorCode::ApprovalRequired),
        "{refused:?}"
    );
    assert_eq!(
        refused.data.as_ref().ok_or("data")?["waiting_for_you"][0]["kind"],
        "eval_held_out"
    );

    let users = library(&[("asks", "Write a haiku about rain.")])?;
    let host = self::host(&users, &printing(&[INIT, LOAD, RESULT]), settings(false))?;
    let plan = ok(send(&host, CLAUDE, Request::EvalPlan(run_fields(None))))?;
    assert_eq!(plan["cases"], json!({ "tuning": 1, "held_out": 0 }));
    assert!(
        plan["notes"]
            .to_string()
            .contains("verdict is on tuning cases only"),
        "{plan}"
    );
    let run_id = start(&host, CLAUDE, None)?;
    ok(status(&host, CLAUDE, &run_id, 50, None))?;
    let result = results(&host, CLAUDE, &run_id, false)?;
    assert_eq!(result["held_out"], Value::Null);
    assert!(
        result["notes"]
            .to_string()
            .contains("verdict is on tuning cases only"),
        "{result}"
    );
    Ok(())
}

/// A result says when the suite changed since the agent's previous run on the skill, and that
/// its verdict is then not comparable with that run's.
#[test]
fn a_result_says_when_the_suite_changed_since_the_agents_previous_run() -> TestResult {
    let fixture = sealed_library()?;
    let host = host(&fixture, &printing(&[INIT, LOAD, RESULT]), settings(false))?;
    let first = start(&host, CLAUDE, None)?;
    ok(status(&host, CLAUDE, &first, 50, None))?;
    // Nothing changed since: every case already ran on this version, so the plan counts no
    // trial and nothing starts.
    let plan = ok(send(&host, CLAUDE, Request::EvalPlan(run_fields(None))))?;
    assert_eq!(plan["first_pass_trials"], 0, "{plan}");
    let again = send(&host, CLAUDE, Request::EvalStart(run_fields(None)));
    assert_eq!(code(&again), Some(ErrorCode::Usage), "{again:?}");
    assert!(
        again
            .error
            .as_ref()
            .is_some_and(|error| error.message.starts_with("up to date")),
        "{again:?}"
    );

    let suite = ok(send(
        &host,
        CLAUDE,
        Request::EvalSuiteGet {
            skill: "haiku-writer".to_owned(),
        },
    ))?;
    ok(send(
        &host,
        CLAUDE,
        Request::EvalSuiteSave {
            skill: "haiku-writer".to_owned(),
            if_match: suite["etag"].as_str().unwrap_or_default().to_owned(),
            cases: vec![EvalCaseInput {
                id: None,
                prompt: "Write a haiku about frost.".to_owned(),
                kind: EvalCaseKind::ShouldLoad,
                passes_when: None,
                fixtures: Vec::new(),
                checks: Vec::new(),
                held_out: false,
            }],
            remove: Vec::new(),
        },
    ))?;
    let changed = start(&host, CLAUDE, None)?;
    ok(status(&host, CLAUDE, &changed, 50, None))?;
    let result = results(&host, CLAUDE, &changed, false)?;
    assert_eq!(result["suite_changed"], true, "{result}");
    assert_eq!(result["previous_run_id"], first.as_str());
    assert_eq!(result["comparable_with_previous_run"], false);
    assert!(
        result["notes"].to_string().contains("not comparable"),
        "{result}"
    );
    Ok(())
}

/// A `kitling` process that owns the Library runs no evals: runs belong to the app, which
/// keeps them going between requests. Suites and results still read.
#[test]
fn a_host_without_an_environment_starts_no_runs() -> TestResult {
    let fixture = sealed_library()?;
    let host = Host::new(Arc::clone(&fixture.runtime), LaneDriver::Inline)
        .with_policy(|| AgentWritePolicy::On)
        .with_eval_settings(|| settings(false));
    for request in [
        Request::EvalStart(run_fields(None)),
        Request::EvalPlan(run_fields(None)),
    ] {
        let refused = send(&host, CLAUDE, request);
        assert_eq!(
            code(&refused),
            Some(ErrorCode::AppUnavailable),
            "{refused:?}"
        );
    }
    assert!(
        send(
            &host,
            CLAUDE,
            Request::EvalSuiteGet {
                skill: "haiku-writer".to_owned()
            }
        )
        .ok
    );
    let unknown = send(
        &host,
        CLAUDE,
        Request::EvalStatus {
            run_id: EvalRunId::try_new("nope")?.to_string(),
            wait_seconds: 0,
            after: None,
        },
    );
    assert_eq!(code(&unknown), Some(ErrorCode::NotFound));
    Ok(())
}

/// Nothing is drafted or run before Set up evals is saved in the app, and a run asks only for
/// harnesses it set up (docs/evals-plan.md, "Agents over MCP and the CLI").
#[test]
fn drafts_and_runs_wait_for_set_up_evals() -> TestResult {
    let fixture = sealed_library()?;
    let not_set_up =
        host(&fixture, &printing(&[INIT, LOAD, RESULT]), settings(false))?.with_eval_setup(|| None);
    for request in [
        Request::EvalPlan(run_fields(None)),
        Request::EvalStart(run_fields(None)),
        Request::EvalCasesDraft {
            skill: "haiku-writer".to_owned(),
        },
    ] {
        let refused = send(&not_set_up, CLAUDE, request);
        assert_eq!(
            code(&refused),
            Some(ErrorCode::SetupRequired),
            "{refused:?}"
        );
        assert_eq!(
            refused.error.map(|error| error.message).as_deref(),
            Some(super::evals::NOT_SET_UP)
        );
    }
    let set_up = host(&fixture, &printing(&[INIT, LOAD, RESULT]), settings(false))?;
    let codex = send(
        &set_up,
        CLAUDE,
        Request::EvalPlan(EvalRunFields {
            harnesses: vec![HarnessId::Codex],
            ..run_fields(None)
        }),
    );
    assert_eq!(code(&codex), Some(ErrorCode::SetupRequired), "{codex:?}");
    assert_eq!(
        codex.error.map(|error| error.message).as_deref(),
        Some(
            "Codex isn't set up for evals in Kitling; evals here run in Claude Code. Leave \
             harnesses out to use those, or ask the user to add it in Kitling → Evals"
        )
    );
    // Left out, the harnesses are the setup's.
    let plan = ok(send(
        &set_up,
        CLAUDE,
        Request::EvalPlan(EvalRunFields {
            harnesses: Vec::new(),
            ..run_fields(None)
        }),
    ))?;
    assert_eq!(plan["harnesses"], json!(["claude-code"]));
    Ok(())
}

/// Drafting asks Claude Code (its stand-in here) and saves nothing; it counts against the day's
/// budget as one trial, since a drafting question reports no usage. haiku-writer leaves model
/// invocation off, so only the user invokes it: no drafted case should load it.
#[test]
fn drafted_cases_save_nothing_and_count_against_the_budget() -> TestResult {
    let fixture = sealed_library()?;
    let answer = r#"{"type":"result","structured_output":{"should":["Write a haiku about tea."],"should_not":["Fix my build."],"tasks":[{"prompt":"Write haiku.md","passes_when":"haiku.md holds a 5-7-5 haiku"}]}}"#;
    // The stand-in answers only on Set up evals' drafting model.
    let body =
        format!("case \"$*\" in *'--model opus'*--json-schema*) printf '%s\\n' '{answer}';; esac");
    let host = host(&fixture, &body, settings(false))?;
    let drafted = ok(send(
        &host,
        CLAUDE,
        Request::EvalCasesDraft {
            skill: "haiku-writer".to_owned(),
        },
    ))?;
    assert_eq!(
        drafted["cases"],
        json!([
            { "prompt": "Fix my build.", "kind": "should_not_load" },
            {
                "prompt": "Write haiku.md",
                "kind": "task",
                "passes_when": "haiku.md holds a 5-7-5 haiku",
            },
        ])
    );
    assert_eq!(
        crate::agent_spend::spent_today(&fixture.runtime, &noon())?.tokens,
        engine::eval_estimate::FALLBACK_TOKENS_PER_TRIAL
    );
    let suite = ok(send(
        &host,
        CLAUDE,
        Request::EvalSuiteGet {
            skill: "haiku-writer".to_owned(),
        },
    ))?;
    assert_eq!(
        suite["etag"],
        fixture.published.as_str(),
        "nothing was saved"
    );
    Ok(())
}

/// A drafted task carries its starting files and file checks over the wire, and saving the
/// draft as it came writes them: the fixtures under `evals/<case>/fixtures/` and the checks as
/// graders after the judged sentence. An unsafe path, an invalid pattern, files on a
/// should-load case, or too many fixtures are refused naming the case and field.
#[test]
#[allow(clippy::too_many_lines)] // One draft, one save, then each refusal in turn.
fn drafted_task_files_and_checks_save_with_the_task() -> TestResult {
    let fixture = sealed_library()?;
    let answer = r#"{"type":"result","structured_output":{"should":[],"should_not":[],"tasks":[{"prompt":"Write poem.md from notes.md","passes_when":"poem.md holds a haiku","fixtures":[{"path":"notes/rain.md","content":"It rained all day.\n"}],"checks":[{"kind":"file_exists","path":"poem.md"},{"kind":"files_match","pattern":"(?i)rain"}]}]}}"#;
    let body =
        format!("case \"$*\" in *'--model opus'*--json-schema*) printf '%s\\n' '{answer}';; esac");
    let host = host(&fixture, &body, settings(false))?;
    let drafted = ok(send(
        &host,
        CLAUDE,
        Request::EvalCasesDraft {
            skill: "haiku-writer".to_owned(),
        },
    ))?;
    assert_eq!(
        drafted["cases"],
        json!([{
            "prompt": "Write poem.md from notes.md",
            "kind": "task",
            "passes_when": "poem.md holds a haiku",
            "fixtures": [{ "path": "notes/rain.md", "content": "It rained all day.\n" }],
            "checks": [
                { "kind": "file_exists", "path": "poem.md" },
                { "kind": "files_match", "pattern": "(?i)rain" },
            ],
        }])
    );

    let suite = ok(send(
        &host,
        CLAUDE,
        Request::EvalSuiteGet {
            skill: "haiku-writer".to_owned(),
        },
    ))?;
    let etag = suite["etag"].as_str().unwrap_or_default().to_owned();
    let save = |cases: Vec<EvalCaseInput>| {
        send(
            &host,
            CLAUDE,
            Request::EvalSuiteSave {
                skill: "haiku-writer".to_owned(),
                if_match: etag.clone(),
                cases,
                remove: Vec::new(),
            },
        )
    };
    // The drafted cases go back exactly as they came.
    let task: Vec<EvalCaseInput> = serde_json::from_value(drafted["cases"].clone())?;
    let refused = |cases: Vec<EvalCaseInput>| {
        let response = save(cases);
        assert_eq!(code(&response), Some(ErrorCode::Usage), "{response:?}");
        response.error.map(|error| error.message)
    };
    let with = |change: &dyn Fn(&mut EvalCaseInput)| {
        let mut case = task[0].clone();
        change(&mut case);
        vec![task[0].clone(), case]
    };
    assert_eq!(
        refused(with(&|case| case.fixtures[0].path = "../escape".to_owned())).as_deref(),
        Some("cases[1].fixtures[0].path: \"../escape\" is not a path inside the workspace")
    );
    assert_eq!(
        refused(with(&|case| case.fixtures.push(case.fixtures[0].clone()))).as_deref(),
        Some("cases[1].fixtures[1].path: \"notes/rain.md\" is already a fixture of this case")
    );
    let bad_pattern = refused(with(&|case| {
        case.checks[1] = EvalFileCheckDto::FilesMatch {
            pattern: "(".to_owned(),
        };
    }));
    assert!(
        bad_pattern
            .as_deref()
            .is_some_and(|message| message
                .starts_with("cases[1].checks[1].pattern: `(` isn't a valid pattern")),
        "{bad_pattern:?}"
    );
    assert_eq!(
        refused(with(&|case| {
            case.kind = EvalCaseKind::ShouldLoad;
            case.passes_when = None;
        }))
        .as_deref(),
        Some(
            "cases[1]: fixtures and checks are for a task case; a should_load or \
             should_not_load case is graded on whether the skill loads"
        )
    );
    assert_eq!(
        refused(with(&|case| {
            case.fixtures = (0..=protocol::evals::MAX_CASE_FIXTURES)
                .map(|index| EvalFixtureDto {
                    path: format!("notes/{index}.md"),
                    content: String::new(),
                })
                .collect();
        }))
        .as_deref(),
        Some("cases[1].fixtures: a task has at most 20 fixtures; got 21")
    );
    assert_eq!(
        refused(with(&|case| {
            case.fixtures[0].content = "x".repeat(protocol::evals::MAX_FIXTURE_BYTES + 1);
        }))
        .as_deref(),
        Some("cases[1].fixtures[0].content: a fixture is at most 65536 bytes; got 65537")
    );

    let saved = ok(save(task))?;
    let id = saved["added"][0].as_str().ok_or("the task's id")?;
    assert_eq!(id, "write-poem-md-from-notes-md", "{saved}");
    let after = ok(send(
        &host,
        CLAUDE,
        Request::EvalSuiteGet {
            skill: "haiku-writer".to_owned(),
        },
    ))?;
    let graders = after["cases"]
        .as_array()
        .and_then(|cases| cases.iter().find(|case| case["id"] == id))
        .map(|case| case["graders"].clone());
    assert_eq!(
        graders,
        Some(json!([
            "(model-judged) poem.md holds a haiku",
            "`poem.md` exists",
            "the files matches /(?i)rain/",
        ]))
    );
    let CommandResult::EvalRevision { revision } = execute(
        &fixture.runtime,
        LibraryCommand::ReadEvalRevision {
            generation: generation(&fixture.runtime)?,
            resource_id: fixture.resource_id.clone(),
            revision_id: RevisionId::try_new(saved["etag"].as_str().unwrap_or_default())?,
        },
    )?
    else {
        return Err("the read answered with another result".into());
    };
    let fixtures: Vec<(&str, &[u8])> = revision
        .files
        .iter()
        .filter(|(file, _)| {
            file.relative_path
                .starts_with(&format!("evals/{id}/fixtures/"))
        })
        .map(|(file, bytes)| (file.relative_path.as_str(), bytes.as_slice()))
        .collect();
    assert_eq!(
        fixtures,
        [(
            "evals/write-poem-md-from-notes-md/fixtures/notes/rain.md",
            b"It rained all day.\n".as_slice()
        )]
    );
    Ok(())
}
