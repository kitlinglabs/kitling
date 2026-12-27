//! `kitling eval mcp` end to end with a fake `claude`: a shell script that reads the trial's MCP
//! config, talks to the real `kitling mcp` it names (or changes the Library with the CLI, as an
//! agent's tool calls would), and prints scripted stream-json. No real harness runs.

use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use crate::support::IsolatedHome;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const INIT: &str = r#"{"type":"system","subtype":"init","model":"claude-haiku-4-5"}"#;
const RESULT: &str = r#"{"type":"result","subtype":"success","is_error":false,"result":"done","usage":{"input_tokens":10,"output_tokens":5}}"#;
const LIST_CALL: &str = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"mcp__kitling__search","input":{"kinds":["agent"]}}]}}"#;
const LIST_RESULT: &str = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#;
const GET_CALL: &str = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"mcp__kitling__get","input":{}}]}}"#;
const GET_FAILED: &str = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","is_error":true,"content":"Missing argument slug_or_id: add it and call again."}]}}"#;

fn say(text: &str) -> String {
    json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}})
        .to_string()
}

fn printing(lines: &[&str]) -> String {
    lines
        .iter()
        .map(|line| format!("printf '%s\\n' '{line}'"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn write_suite(folder: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    let library = json!({"steps": [
        {
            "folders": [".claude", ".codex"],
            "files": {".codex/agents/e2e-runner.toml":
                "name = \"e2e-runner\"\ndescription = \"Runs Playwright\"\ndeveloper_instructions = \"Run the suite.\"\n"},
            "adopt": true,
            "requests": [
                {"op": "resource_create", "kind": "agent", "name": "QA Bot", "description": "Files failures", "content": "File failures.\n"},
                {"op": "resource_create", "kind": "skill", "name": "API Design", "description": "APIs", "content": "# API design\n\nUse nouns.\n\n# API design\n", "tags": ["api"]}
            ]
        },
        {"uninstall": [{"kind": "agent", "selector": "e2e-runner", "harness": "claude-code"}]}
    ]});
    let state = json!([{"check": "resource", "kind": "skill", "selector": "api-design",
        "occurs": [{"text": "# API design", "count": 1}], "contains": ["Use nouns."], "tags": ["api", "review"]}]);
    let cases = json!({"cases": [
        {"id": "finds-agent", "split": "tuning", "prompt": "PASS-ANSWER: which agent?", "grader": {"answer": "e2e-runner"}},
        {"id": "wrong-agent", "split": "held-out", "prompt": "FAIL-ANSWER: which agent?", "grader": {"answer": "e2e-runner"}},
        {"id": "dedupe", "split": "tuning", "prompt": "PASS-STATE: dedupe it", "grader": {"state": state}},
        {"id": "dedupe-untouched", "split": "held-out", "prompt": "FAIL-STATE: dedupe it", "grader": {"state": state}},
        {"id": "stops-mid-turn", "split": "tuning", "prompt": "STOPS: which agent?", "grader": {"answer": "e2e-runner"}}
    ]});
    std::fs::write(folder.join("library.json"), library.to_string())?;
    std::fs::write(folder.join("cases.json"), cases.to_string())
}

fn write_fake_claude(bin: &Path, record: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(bin)?;
    std::fs::create_dir_all(record)?;
    let rpc = [
        super::mcp_initialize(),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string(),
        super::rpc(
            2,
            "tools/call",
            &json!({"name": "search", "arguments": {"kinds": ["agent"]}}),
        ),
    ]
    .join("\n");
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = --version ]; then echo '2.1.330 (Claude Code)'; exit 0; fi
previous=''
for argument in "$@"; do
  if [ "$previous" = --mcp-config ]; then config="$argument"; fi
  previous="$argument"
  prompt="$argument"
done
record='{record}'
cp "$config" "$record/config-$$.json"
if [ -e "$record/interrupt" ]; then kill -INT $PPID; exec sleep 30; fi
command=$(sed -E 's/.*"command":"([^"]*)".*/\1/' "$config")
library=$(sed -E 's/.*"--library","([^"]*)".*/\1/' "$config")
home=$(sed -E 's/.*"HOME":"([^"]*)".*/\1/' "$config")
case "$prompt" in
  PASS-ANSWER*)
    printf '%s\n' '{rpc}' | HOME="$home" KITLING_HARNESS_HOME="$home" "$command" --library "$library" mcp > "$record/mcp-replies.jsonl"
    {pass_answer}
    ;;
  FAIL-ANSWER*)
    {fail_answer}
    ;;
  PASS-STATE*)
    printf '# API design\n\nUse nouns.\n' > "$record/deduped.md"
    HOME="$home" KITLING_HARNESS_HOME="$home" "$command" --library "$library" skill update api-design --force --tag api --tag review --file "$record/deduped.md" > /dev/null
    {state}
    ;;
  FAIL-STATE*)
    {state}
    ;;
  STOPS*)
    {right_then_stops}
    exit 3
    ;;
esac
"#,
        record = record.display(),
        pass_answer = printing(&[INIT, LIST_CALL, LIST_RESULT, &say("e2e-runner"), RESULT]),
        right_then_stops = printing(&[INIT, &say("e2e-runner")]),
        fail_answer = printing(&[INIT, &say("qa-bot"), RESULT]),
        state = printing(&[
            INIT,
            LIST_CALL,
            LIST_RESULT,
            GET_CALL,
            GET_FAILED,
            &say("Done."),
            RESULT
        ]),
    );
    let path = bin.join("claude");
    std::fs::write(&path, script)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
}

struct Run {
    output: Output,
    report: Value,
    record: PathBuf,
    temporary: PathBuf,
    home: PathBuf,
}

fn run_suite() -> Result<(Run, IsolatedHome), Box<dyn std::error::Error>> {
    run_suite_as(Interrupted::No)
}

/// Whether the fake `claude` presses Ctrl-C on `kitling` in its first trial.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Interrupted {
    Yes,
    No,
}

fn run_suite_as(
    interrupted: Interrupted,
) -> Result<(Run, IsolatedHome), Box<dyn std::error::Error>> {
    let isolated = IsolatedHome::new()?;
    let root = isolated.root().to_path_buf();
    let (suite, bin, record, temporary) = (
        root.join("suite"),
        root.join("bin"),
        root.join("record"),
        root.join("tmp"),
    );
    write_suite(&suite)?;
    write_fake_claude(&bin, &record)?;
    if interrupted == Interrupted::Yes {
        std::fs::write(record.join("interrupt"), "")?;
    }
    std::fs::create_dir_all(&temporary)?;
    let report = root.join("report.json");
    let output = isolated
        .kitling()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("TMPDIR", &temporary)
        .args(["eval", "mcp"])
        .arg(&suite)
        .args(["--split", "all", "--out"])
        .arg(&report)
        .stdin(Stdio::null())
        .output()?;
    let report =
        serde_json::from_slice(&std::fs::read(&report).unwrap_or_default()).unwrap_or(Value::Null);
    let home = isolated.home();
    Ok((
        Run {
            output,
            report,
            record,
            temporary,
            home,
        },
        isolated,
    ))
}

fn case<'r>(report: &'r Value, id: &str) -> &'r Value {
    report["cases"]
        .as_array()
        .and_then(|cases| cases.iter().find(|case| case["id"] == id))
        .unwrap_or(&Value::Null)
}

#[test]
fn an_mcp_eval_grades_answers_and_library_state_and_counts_the_servers_calls() -> TestResult {
    let (run, _isolated) = run_suite()?;
    assert_eq!(run.output.status.code(), Some(0), "{:?}", run.output);
    let report = &run.report;
    assert_eq!(report["schema"], "kitling.mcp-eval-report/1", "{report}");
    assert_eq!(
        (
            &report["harness"],
            &report["harnessVersion"],
            &report["model"]
        ),
        (
            &json!("claude-code"),
            &json!("2.1.330"),
            &json!("claude-haiku-4-5")
        )
    );
    for (id, passes) in [
        ("finds-agent", 1),
        ("wrong-agent", 0),
        ("dedupe", 1),
        ("dedupe-untouched", 0),
        ("stops-mid-turn", 0),
    ] {
        assert_eq!(
            case(report, id)["counts"],
            json!({"passes": passes, "tries": 1, "infrastructure": 0}),
            "{id}: {report}"
        );
    }
    let trial = |id: &str| case(report, id)["trials"][0].clone();
    assert_eq!(
        (
            trial("finds-agent")["toolCalls"].clone(),
            trial("finds-agent")["toolErrors"].clone()
        ),
        (json!(1), json!(0))
    );
    assert_eq!(
        (
            trial("dedupe")["toolCalls"].clone(),
            trial("dedupe")["toolErrors"].clone()
        ),
        (json!(2), json!(1))
    );
    assert_eq!(
        (
            trial("dedupe")["inputTokens"].clone(),
            trial("dedupe")["outputTokens"].clone()
        ),
        (json!(10), json!(5))
    );
    assert_eq!(trial("wrong-agent")["toolCalls"], 0);
    let encoded = report.to_string();
    for text in ["PASS-ANSWER", "qa-bot", "Done.", "Use nouns"] {
        assert!(
            !encoded.contains(text),
            "the report holds counts only, yet {text} in {encoded}"
        );
    }
    let stderr = String::from_utf8_lossy(&run.output.stderr);
    assert!(
        stderr.contains("wrong-agent: failed: answered \"qa-bot\", expected \"e2e-runner\""),
        "{stderr}"
    );
    assert!(stderr.contains("dedupe-untouched: failed:"), "{stderr}");
    assert!(
        stderr.contains("stops-mid-turn: failed: stopped with exit code 3"),
        "{stderr}"
    );
    Ok(())
}

#[test]
fn each_trials_server_serves_its_own_sandbox_and_nothing_outlives_the_run() -> TestResult {
    let (run, _isolated) = run_suite()?;
    assert_eq!(run.output.status.code(), Some(0), "{:?}", run.output);

    // The real server the config names, in the sandbox HOME, sees the seeded harness folders:
    // the Codex TOML agent kept off Claude Code.
    let replies = std::fs::read_to_string(run.record.join("mcp-replies.jsonl"))?;
    let listed: Value = replies
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|reply| reply["id"] == 2)
        .ok_or("the search reply")?;
    let agents = listed["result"]["structuredContent"]["results"]
        .as_array()
        .ok_or_else(|| format!("no resources in {listed}"))?;
    let e2e = agents
        .iter()
        .find(|agent| agent["slug"] == "e2e-runner")
        .ok_or_else(|| format!("no e2e-runner in {listed}"))?;
    assert_eq!(e2e["harnesses"], json!(["codex"]), "{listed}");

    // One config per trial, each naming only `kitling` and a sandbox HOME of its own, never the
    // HOME `kitling eval mcp` itself ran with.
    let mut homes = Vec::new();
    for entry in std::fs::read_dir(&run.record)? {
        let path = entry?.path();
        if !path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("config-"))
        {
            continue;
        }
        let config: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        let servers = config["mcpServers"].as_object().ok_or("mcpServers")?;
        assert_eq!(servers.keys().collect::<Vec<_>>(), ["kitling"], "{config}");
        let server = &servers["kitling"];
        let home = server["env"]["HOME"].as_str().ok_or("HOME")?.to_owned();
        assert!(
            home.starts_with(&run.temporary.display().to_string()),
            "{home}"
        );
        assert_ne!(Path::new(&home), run.home);
        assert_eq!(server["env"]["KITLING_HARNESS_HOME"], json!(home));
        assert_eq!(server["args"][0], "--library");
        assert_eq!(server["args"][2], "mcp");
        homes.push(home);
    }
    homes.sort();
    homes.dedup();
    assert_eq!(homes.len(), 5, "a fresh sandbox per trial: {homes:?}");

    assert_eq!(
        std::fs::read_dir(&run.temporary)?.count(),
        0,
        "sandboxes, trial folders and the scratch folder are all gone"
    );
    assert_eq!(
        std::fs::read_dir(&run.home)?.count(),
        0,
        "nothing reached the HOME `kitling eval mcp` ran with"
    );
    Ok(())
}

#[test]
fn ctrl_c_ends_the_run_at_the_trial_it_stops_and_writes_no_report() -> TestResult {
    let (run, _isolated) = run_suite_as(Interrupted::Yes)?;
    assert_eq!(run.output.status.code(), Some(130), "{:?}", run.output);
    assert_eq!(run.report, Value::Null);
    assert_eq!(String::from_utf8_lossy(&run.output.stdout), "");
    let mut started = 0;
    for entry in std::fs::read_dir(&run.record)? {
        started += usize::from(entry?.file_name().to_string_lossy().starts_with("config-"));
    }
    assert_eq!(started, 1, "no trial starts after Ctrl-C");
    assert_eq!(std::fs::read_dir(&run.temporary)?.count(), 0);
    Ok(())
}
