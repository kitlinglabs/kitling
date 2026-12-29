//! Trials against fake harness binaries: shell scripts that print recorded Claude Code
//! stream-json, so load, no load, crash, timeout and a login failure are all covered without a
//! real harness or network.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use domain::eval_result::{Arm, InfrastructureReason, TrialOutcome};
use domain::eval_suite::CaseId;
use domain::harness::HarnessId;
use tempfile::TempDir;

use super::arm::{SkillUnderEval, from_folder};
use super::probe::HarnessSetup;
use super::runner::{ConfirmChanged, EvalProgress, EvalRunRequest, NeverPause, RunWaits, run_eval};
use super::trial::{ArmInput, TrialRequest, run_trial};
use engine::eval_estimate::Parallelism;
use engine::eval_run::{RunDepth, RunPass, RunPause};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const INIT: &str = r#"{"type":"system","subtype":"init","model":"claude-haiku-4-5"}"#;
const RESULT: &str = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","usage":{"input_tokens":10,"output_tokens":5}}"#;
const LOAD: &str = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Skill","input":{"skill":"kitling:haiku-writer"}}]}}"#;
const REPLY: &str =
    r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Rain on the window"}]}}"#;
const NOT_LOGGED_IN: &str = r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in · Please run /login","usage":{"input_tokens":0,"output_tokens":0}}"#;
/// Claude Code's answer to a model it doesn't know (2.1.330 says "There's an issue with the
/// selected model (sonet)…"; the apostrophe is left out here for the shell's quoting).
const UNKNOWN_MODEL: &str = r#"{"type":"result","subtype":"success","is_error":true,"result":"There is an issue with the selected model (sonet). It may not exist or you may not have access to it.","usage":{"input_tokens":0,"output_tokens":0}}"#;

struct Fixture {
    folder: TempDir,
    skill: SkillUnderEval,
}

fn skill() -> TestResult<Fixture> {
    skill_with(&[])
}

fn skill_with(extra: &[(&str, &str)]) -> TestResult<Fixture> {
    let folder = TempDir::new()?;
    let root = folder.path().join("haiku-writer");
    for &(path, content) in [
        (
            "SKILL.md",
            "---\nname: haiku-writer\ndescription: Writes haiku in 5-7-5 form. Use when the user asks for a haiku.\n---\n\n# Haiku\n",
        ),
        ("evals/asks/prompt.md", "Write a haiku about rain."),
        (
            "evals/asks/graders/loads.md",
            "---\ntype: tool_used\ntool: Skill\n---\n",
        ),
        ("evals/unrelated/prompt.md", "-v: what does this flag do?"),
        (
            "evals/unrelated/graders/no.md",
            "---\ntype: tool_used\ntool: Skill\nmin: 0\nmax: 0\n---\n",
        ),
    ]
    .iter()
    .chain(extra)
    {
        let path = root.join(path);
        fs::create_dir_all(path.parent().ok_or("no parent")?)?;
        fs::write(path, content)?;
    }
    let skill = from_folder(&root)?;
    Ok(Fixture { folder, skill })
}

fn fake_harness(folder: &Path, body: &str) -> TestResult<HarnessSetup> {
    let script = folder.join("fake-claude");
    let record = folder.join("args");
    let pid = folder.join("pid");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\necho $$ > '{}'\nfor argument in \"$@\"; do printf '%s\\n' \"$argument\"; done > '{}'\n{body}\n",
            pid.display(),
            record.display()
        ),
    )?;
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

fn lookup(name: &str) -> Option<OsString> {
    match name {
        "PATH" => Some("/usr/bin:/bin".into()),
        "HOME" => Some("/nonexistent-home".into()),
        "SECRET_TOKEN" => Some("leak".into()),
        _ => None,
    }
}

fn trial(
    fixture: &Fixture,
    setup: &HarnessSetup,
    case: &str,
    timeout: Duration,
    cancel: &AtomicBool,
) -> TestResult<TrialOutcome> {
    let suite = fixture
        .skill
        .suite
        .as_ref()
        .ok_or("the fixture has tests")?;
    let case = suite
        .case(&CaseId::try_new(case)?)
        .ok_or("the case exists")?;
    let run = run_trial(
        &TrialRequest {
            effort: None,
            setup,
            case,
            arm: &fixture.skill.arm,
            model: None,
            timeout,
            budget_usd: None,
            scratch: &fixture.folder.path().join("scratch"),
            env: &lookup,
            judge: None,
            mcp: None,
        },
        cancel,
    );
    Ok(run.outcome)
}

fn arguments(folder: &Path) -> Vec<String> {
    fs::read_to_string(folder.join("args"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_load_passes_a_should_load_case_and_the_sandbox_is_always_on() -> TestResult {
    let fixture = skill()?;
    let setup = fake_harness(fixture.folder.path(), &printing(&[INIT, LOAD, RESULT]))?;
    let outcome = trial(
        &fixture,
        &setup,
        "asks",
        Duration::from_secs(20),
        &AtomicBool::new(false),
    )?;
    assert_eq!(outcome, TrialOutcome::Pass);

    let arguments = arguments(fixture.folder.path());
    for required in [
        "--permission-mode",
        "acceptEdits",
        "--setting-sources",
        "project",
        "--strict-mcp-config",
        "--plugin-dir",
    ] {
        assert!(
            arguments.iter().any(|argument| argument == required),
            "{required} in {arguments:?}"
        );
    }
    assert!(
        !arguments
            .iter()
            .any(|argument| argument.contains("bypassPermissions")
                || argument.contains("dangerously")),
        "{arguments:?}"
    );
    assert_eq!(
        &arguments[arguments.len() - 2..],
        ["--", "Write a haiku about rain."]
    );
    assert_eq!(
        fs::read_dir(fixture.folder.path().join("scratch"))?.count(),
        0,
        "no scratch folder outlives its trial"
    );
    Ok(())
}

#[test]
fn no_load_passes_a_should_not_load_case_and_a_dash_prompt_stays_a_prompt() -> TestResult {
    let fixture = skill()?;
    let setup = fake_harness(fixture.folder.path(), &printing(&[INIT, REPLY, RESULT]))?;
    assert_eq!(
        trial(
            &fixture,
            &setup,
            "unrelated",
            Duration::from_secs(20),
            &AtomicBool::new(false)
        )?,
        TrialOutcome::Pass
    );
    assert_eq!(
        arguments(fixture.folder.path()).last().map(String::as_str),
        Some("-v: what does this flag do?")
    );
    assert!(matches!(
        trial(
            &fixture,
            &setup,
            "asks",
            Duration::from_secs(20),
            &AtomicBool::new(false)
        )?,
        TrialOutcome::Fail { .. }
    ));
    Ok(())
}

/// `whoami` is also in `/usr/bin`, which `/etc/zprofile` and `/etc/profile` put first again.
#[test]
fn a_codex_login_shell_runs_the_stand_in_not_the_system_tool() -> TestResult {
    let fixture = skill_with(&[
        (
            "evals/asks-who/case.yaml",
            "execution:\n  prompt: Who am I?\ngraders:\n\
             \x20 - type: stand_in_called\n    tool: whoami\n    pattern: from-zsh\n\
             \x20 - type: stand_in_called\n    tool: whoami\n    pattern: from-bash\n\
             \x20 - type: stand_in_called\n    tool: whoami\n    pattern: from-sh\n\
             stand_ins:\n  - tool: whoami\n    reply: replies/whoami\n",
        ),
        ("evals/asks-who/replies/whoami", "someone"),
    ])?;
    let folder = fixture.folder.path();
    let commands = ["zsh", "bash", "sh"]
        .map(|shell| format!("/bin/{shell} -lc 'whoami from-{shell}' >/dev/null 2>&1"))
        .join("\n");
    let mut setup = fake_harness(
        folder,
        &format!(
            "{commands}\n{}",
            printing(&[
                r#"{"type":"thread.started","thread_id":"t"}"#,
                r#"{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}"#,
            ])
        ),
    )?;
    setup.harness = HarnessId::Codex;
    setup.spec = harnesses::spec::spec(HarnessId::Codex)
        .headless
        .as_ref()
        .ok_or("Codex has a headless spec")?;
    setup.user_configuration = Some(folder.join("user-codex"));
    assert_eq!(
        trial(
            &fixture,
            &setup,
            "asks-who",
            Duration::from_secs(20),
            &AtomicBool::new(false)
        )?,
        TrialOutcome::Pass
    );
    Ok(())
}

/// How a trial ends without an answer. A crash, a sign-out, and a timeout before the harness
/// started are infrastructure. A trigger trial that started and then timed out is graded: it
/// didn't load the skill in time, which is its answer (a should-load case fails, a shouldn't
/// passes). A task trial that started and timed out fails with why: a hang never passes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ending {
    Crashed,
    NeverStarted,
    StartedShouldLoad,
    StartedShouldNotLoad,
    StartedTask,
    SignedOut,
}

const ENDINGS: [Ending; 6] = [
    Ending::Crashed,
    Ending::NeverStarted,
    Ending::StartedShouldLoad,
    Ending::StartedShouldNotLoad,
    Ending::StartedTask,
    Ending::SignedOut,
];

/// A fake that never prints times out at once.
const NEVER_STARTED_TIMEOUT: Duration = Duration::from_millis(50);

/// A fake that prints its init line first has printed it by then, even while the whole workspace
/// suite loads the machine; 200 ms was not enough under `cargo xtask verify`'s test gate, and a
/// deadline that passes before the shell starts looks like a trial that never did.
const STARTED_TIMEOUT: Duration = Duration::from_secs(1);

fn trial_ending(ending: Ending) -> TestResult {
    let fixture = skill_with(&[
        ("evals/writes/prompt.md", "Write a haiku about rain."),
        (
            "evals/writes/graders/file.md",
            "---\ntype: file_exists\npath: poem.md\n---\n",
        ),
    ])?;
    let folder = fixture.folder.path();
    let never = AtomicBool::new(false);
    let slow = || fake_harness(folder, &format!("{}\nsleep 30", printing(&[INIT])));
    match ending {
        Ending::Crashed => {
            let crash = fake_harness(folder, "echo 'segfault in node' >&2\nexit 3")?;
            let TrialOutcome::Infrastructure {
                reason: InfrastructureReason::Crashed { exit_code, detail },
            } = trial(&fixture, &crash, "asks", Duration::from_secs(20), &never)?
            else {
                panic!("a crash is infrastructure");
            };
            assert_eq!((exit_code, detail.as_str()), (Some(3), "segfault in node"));
        }
        Ending::NeverStarted => {
            let never_started = fake_harness(folder, "sleep 30")?;
            let started = Instant::now();
            assert_eq!(
                trial(
                    &fixture,
                    &never_started,
                    "asks",
                    NEVER_STARTED_TIMEOUT,
                    &never
                )?,
                TrialOutcome::Infrastructure {
                    reason: InfrastructureReason::TimedOut { seconds: 0 },
                },
                "a trigger trial that never started is infrastructure"
            );
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "the timeout kills the child"
            );
        }
        Ending::StartedShouldLoad => {
            let TrialOutcome::Fail { failed } =
                trial(&fixture, &slow()?, "asks", STARTED_TIMEOUT, &never)?
            else {
                panic!("a started should-load trial that timed out fails");
            };
            assert_eq!(
                failed
                    .iter()
                    .map(|failure| failure.observed.as_str())
                    .collect::<Vec<_>>(),
                ["the skill didn't load"]
            );
        }
        Ending::StartedShouldNotLoad => assert_eq!(
            trial(&fixture, &slow()?, "unrelated", STARTED_TIMEOUT, &never)?,
            TrialOutcome::Pass,
            "a started shouldn't-load trial that timed out passes"
        ),
        Ending::StartedTask => assert_eq!(
            trial(&fixture, &slow()?, "writes", STARTED_TIMEOUT, &never)?,
            TrialOutcome::Fail {
                failed: vec![domain::eval_result::GraderFailure {
                    check: engine::eval_ending::UNFINISHED_CHECK.to_owned(),
                    observed: "didn't finish within 1 s".to_owned(),
                }]
            },
            "a started task trial's timeout fails"
        ),
        Ending::SignedOut => {
            let logged_out = fake_harness(folder, &printing(&[INIT, NOT_LOGGED_IN]))?;
            assert_eq!(
                trial(
                    &fixture,
                    &logged_out,
                    "asks",
                    Duration::from_secs(20),
                    &never
                )?,
                TrialOutcome::Infrastructure {
                    reason: InfrastructureReason::NotLoggedIn
                }
            );
        }
    }
    Ok(())
}

macro_rules! endings {
    ($($name:ident: $ending:ident;)*) => {
        $(
            #[test]
            fn $name() -> TestResult {
                trial_ending(Ending::$ending)
            }
        )*

        #[test]
        fn every_ending_has_its_test() {
            let tested = [$(Ending::$ending),*];
            for ending in ENDINGS {
                assert!(tested.contains(&ending), "{ending:?} has no test");
            }
        }
    };
}

endings! {
    a_crash_is_infrastructure: Crashed;
    a_trial_that_never_started_is_infrastructure: NeverStarted;
    a_started_should_load_trial_that_timed_out_fails: StartedShouldLoad;
    a_started_should_not_load_trial_that_timed_out_passes: StartedShouldNotLoad;
    a_started_task_trial_that_timed_out_fails_as_unfinished: StartedTask;
    a_sign_out_is_infrastructure: SignedOut;
}

#[test]
fn cancel_kills_the_child() -> TestResult {
    let fixture = skill()?;
    let setup = fake_harness(
        fixture.folder.path(),
        &format!("{}\nsleep 30", printing(&[INIT])),
    )?;
    // The script's first act is writing its pid; as a named pipe, that write waits until the
    // canceller reads it, so the cancel lands while the harness runs, with no timer.
    let pid_pipe = fixture.folder.path().join("pid");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&pid_pipe)
            .status()?
            .success()
    );
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    // Not scoped: if the harness never started, the canceller would wait on the pipe forever,
    // and the assertion below fails instead of the test hanging.
    let canceller = {
        let cancel = std::sync::Arc::clone(&cancel);
        std::thread::spawn(move || {
            let pid = fs::read_to_string(&pid_pipe);
            cancel.store(true, Ordering::Relaxed);
            pid
        })
    };
    let outcome = trial(&fixture, &setup, "asks", Duration::from_secs(60), &cancel)?;
    assert_eq!(
        outcome,
        TrialOutcome::Infrastructure {
            reason: InfrastructureReason::Cancelled
        }
    );
    let pid = canceller.join().map_err(|_| "the canceller panicked")??;
    let alive = std::process::Command::new("kill")
        .args(["-0", pid.trim()])
        .status()?
        .success();
    assert!(!alive, "the harness process {pid} is gone");
    Ok(())
}

#[test]
fn the_child_environment_carries_no_app_secret() -> TestResult {
    let fixture = skill()?;
    let env_file: PathBuf = fixture.folder.path().join("env");
    let setup = fake_harness(
        fixture.folder.path(),
        &format!(
            "env > '{}'\n{}",
            env_file.display(),
            printing(&[INIT, RESULT])
        ),
    )?;
    trial(
        &fixture,
        &setup,
        "unrelated",
        Duration::from_secs(20),
        &AtomicBool::new(false),
    )?;
    let environment = fs::read_to_string(env_file)?;
    assert!(!environment.contains("SECRET_TOKEN"), "{environment}");
    assert!(
        environment.contains("HOME=/nonexistent-home"),
        "{environment}"
    );
    Ok(())
}

#[test]
fn the_delivered_digest_ignores_evals_and_follows_every_delivered_file() -> TestResult {
    let digest = |extra: &[(&str, &str)]| -> TestResult<_> {
        Ok(skill_with(extra)?.skill.arm.delivered_digest())
    };
    let base = digest(&[])?;
    assert_eq!(
        digest(&[
            ("evals/more/prompt.md", "Write a haiku about snow."),
            (
                "evals/more/graders/loads.md",
                "---\ntype: tool_used\ntool: Skill\n---\n",
            ),
        ])?,
        base,
        "a new case delivers the same files"
    );
    assert_ne!(
        digest(&[("scripts/count.sh", "wc -w\n")])?,
        base,
        "a new delivered file changes it"
    );
    assert_eq!(
        ArmInput::NoSkill.delivered_digest(),
        domain::eval_suite::DeliveredDigest::nothing()
    );
    assert_ne!(ArmInput::NoSkill.delivered_digest(), base);
    Ok(())
}

#[test]
fn a_run_counts_every_case_and_records_counts_only() -> TestResult {
    let fixture = skill()?;
    let setup = fake_harness(fixture.folder.path(), &printing(&[INIT, LOAD, RESULT]))?;
    let suite = fixture.skill.suite.clone().ok_or("the fixture has tests")?;
    let request = EvalRunRequest {
        efforts: BTreeMap::new(),
        suite: suite.clone(),
        arms: vec![fixture.skill.arm.clone(), ArmInput::NoSkill],
        harnesses: vec![setup],
        models: BTreeMap::new(),
        cases: Vec::new(),
        depth: engine::eval_run::RunDepth::Trials(std::num::NonZeroU32::MIN.saturating_add(1)),
        cells: engine::eval_run::RunCells::All,
        reused: Vec::new(),
        confirm: ConfirmChanged::No,
        timeout: Duration::from_secs(20),
        budget_usd: None,
        run_budget_usd_micros: None,
        scratch: fixture.folder.path().join("scratch"),
        parallelism: Parallelism::ONE_PER_HARNESS,
        judge: None,
        expected_trial_tokens: None,
    };
    let mut started = 0;
    let report = run_eval(
        &request,
        &lookup,
        &NeverPause,
        &AtomicBool::new(false),
        &mut |progress| {
            if matches!(progress, super::runner::EvalProgress::TrialStarted { .. }) {
                started += 1;
            }
        },
    );
    assert_eq!(
        (report.trials.len(), started),
        (4, 4),
        "both cases are trigger cases, so the no-skill arm runs none of them"
    );
    let results = report.results(suite.digest(), "2026-11-22T00:00:00Z", "0.1.0");
    assert_eq!(results.len(), 1, "only the Revision arm makes a record");
    let record = &results[0];
    let asks = record.cases[&CaseId::try_new("asks")?];
    let unrelated = record.cases[&CaseId::try_new("unrelated")?];
    assert_eq!((asks.passes(), asks.tries()), (2, 2));
    assert_eq!((unrelated.passes(), unrelated.tries()), (0, 2));
    assert_eq!(record.model, "claude-haiku-4-5");
    assert!(report.trials.iter().all(|trial| trial.arm != Arm::NoSkill));
    Ok(())
}

fn quick_check(fixture: &Fixture, setups: Vec<HarnessSetup>, workers: u32) -> EvalRunRequest {
    EvalRunRequest {
        efforts: BTreeMap::new(),
        suite: fixture
            .skill
            .suite
            .clone()
            .unwrap_or_else(|| panic!("tests")),
        arms: vec![fixture.skill.arm.clone()],
        harnesses: setups,
        models: BTreeMap::new(),
        cases: Vec::new(),
        depth: RunDepth::QuickCheck,
        cells: engine::eval_run::RunCells::All,
        reused: Vec::new(),
        confirm: ConfirmChanged::No,
        timeout: Duration::from_secs(20),
        budget_usd: None,
        run_budget_usd_micros: None,
        parallelism: Parallelism {
            workers_per_harness: std::num::NonZeroU32::new(workers)
                .unwrap_or(std::num::NonZeroU32::MIN),
        },
        scratch: fixture.folder.path().join("scratch"),
        judge: None,
        expected_trial_tokens: None,
    }
}

/// A fake harness in its own `folder` that marks its trial `arrived.<pid>` in `meeting`, then
/// answers once `together` trials arrived (bounded at 20 s, the trial's timeout): it answers
/// only when that many trials run at once.
fn meeting_harness(
    folder: &Path,
    harness: HarnessId,
    meeting: &Path,
    together: usize,
) -> TestResult<HarnessSetup> {
    fs::create_dir_all(folder)?;
    let body = format!(
        "touch '{meeting}/arrived.'$$\ni=0\nwhile [ \"$(ls '{meeting}' | wc -l)\" -lt {together} ] && [ $i -lt 2000 ]; do sleep 0.01; i=$((i+1)); done\n{}",
        printing(&[INIT, LOAD, RESULT]),
        meeting = meeting.display(),
    );
    Ok(HarnessSetup {
        harness,
        ..fake_harness(folder, &body)?
    })
}

#[test]
fn harnesses_run_side_by_side_each_with_its_workers() -> TestResult {
    let fixture = skill()?;
    let root = fixture.folder.path().to_path_buf();
    let table = [
        // Two harnesses, one worker each: Claude Code's first trial waits for Codex's.
        (
            "side-by-side",
            vec![HarnessId::ClaudeCode, HarnessId::Codex],
            1,
            2,
        ),
        // One harness, two workers: its two trials wait for each other.
        ("two-workers", vec![HarnessId::ClaudeCode], 2, 2),
    ];
    for (name, harnesses, workers, together) in table {
        let meeting = root.join(format!("meeting-{name}"));
        fs::create_dir_all(&meeting)?;
        let setups = harnesses
            .iter()
            .map(|harness| {
                let folder = root.join(format!("{name}-{}", harness.wire_value()));
                meeting_harness(&folder, *harness, &meeting, together)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let request = quick_check(&fixture, setups, workers);
        let (mut planned, mut started) = (Vec::new(), Vec::new());
        let report = run_eval(
            &request,
            &lookup,
            &NeverPause,
            &AtomicBool::new(false),
            &mut |progress| match progress {
                EvalProgress::Planned { pass, cases, work } => {
                    planned.push((pass, cases, work.trials()));
                }
                EvalProgress::TrialStarted { number, total, .. } => started.push((number, total)),
                EvalProgress::TrialFinished { .. }
                | EvalProgress::Paused(_)
                | EvalProgress::Resumed => {}
            },
        );
        let trials = 2 * harnesses.len();
        assert_eq!(
            planned,
            [(RunPass::First, 2, u32::try_from(trials)?)],
            "{name}"
        );
        assert_eq!(
            started,
            (1..=trials)
                .map(|number| (number, trials))
                .collect::<Vec<_>>(),
            "{name}"
        );
        assert_eq!(report.trials.len(), trials, "{name}");
        assert!(
            report
                .trials
                .iter()
                .all(|trial| !matches!(trial.outcome, TrialOutcome::Infrastructure { .. })),
            "{name}: every trial met the others and was graded: {:?}",
            report.trials
        );
    }
    Ok(())
}

/// A run of the fixture's two cases, four trials each, on `workers` workers: every trial says
/// it cost $0.40. Returns the cap each trial was given, in order, and the run's report.
fn dollar_run(
    workers: u32,
    budget_usd_micros: u64,
) -> TestResult<(Vec<String>, engine::eval_run::EvalRunReport)> {
    let fixture = skill()?;
    let caps = fixture.folder.path().join("caps");
    let costing = RESULT.replace("\"usage\"", "\"total_cost_usd\":0.4,\"usage\"");
    let body = format!(
        "while [ $# -gt 0 ]; do if [ \"$1\" = --max-budget-usd ]; then echo \"$2\" >> '{}'; fi; shift; done\n{}",
        caps.display(),
        printing(&[INIT, &costing]),
    );
    let setup = fake_harness(fixture.folder.path(), &body)?;
    let request = EvalRunRequest {
        depth: RunDepth::Trials(std::num::NonZeroU32::new(4).ok_or("four trials")?),
        run_budget_usd_micros: Some(budget_usd_micros),
        ..quick_check(&fixture, vec![setup], workers)
    };
    let report = run_eval(
        &request,
        &lookup,
        &NeverPause,
        &AtomicBool::new(false),
        &mut |_| {},
    );
    let caps = fs::read_to_string(caps)?
        .lines()
        .map(str::to_owned)
        .collect();
    Ok((caps, report))
}

#[test]
fn a_run_stops_once_its_trials_spent_its_dollars() -> TestResult {
    let (caps, report) = dollar_run(1, 1_000_000)?;
    assert_eq!(caps, ["1.00", "0.60", "0.20"], "each gets what is left");
    assert_eq!(report.trials.len(), 3);
    assert!(report.out_of_dollars);

    let (caps, report) = dollar_run(1, 100_000_000)?;
    assert_eq!(caps.len(), 8);
    assert!(!report.out_of_dollars, "a budget with room changes nothing");
    Ok(())
}

#[test]
fn trials_side_by_side_share_a_runs_dollars() -> TestResult {
    let (caps, report) = dollar_run(2, 1_000_000)?;
    let first: Vec<&str> = caps.iter().take(2).map(String::as_str).collect();
    assert!(
        first.iter().all(|cap| *cap != "1.00"),
        "no trial holds the whole budget while another can start: {caps:?}"
    );
    assert!(report.trials.len() < 8, "{caps:?}");
    assert!(report.out_of_dollars);
    Ok(())
}

#[test]
fn a_standard_run_adds_a_third_trial_only_where_two_disagree() -> TestResult {
    let fixture = skill()?;
    // The skill loads on the 2nd, 3rd and 4th calls only: `asks` (should load) fails then
    // passes, `unrelated` (shouldn't load) fails twice, and `asks`'s third call fails.
    let count = fixture.folder.path().join("calls");
    let body = format!(
        "n=$(( $(cat '{count}' 2>/dev/null || echo 0) + 1 ))\necho $n > '{count}'\ncase $n in\n2|3|4)\n{}\n;;\n*)\n{}\n;;\nesac",
        printing(&[INIT, LOAD, RESULT]),
        printing(&[INIT, REPLY, RESULT]),
        count = count.display(),
    );
    let setup = fake_harness(fixture.folder.path(), &body)?;
    let suite = fixture.skill.suite.clone().ok_or("the fixture has tests")?;
    let request = EvalRunRequest {
        efforts: BTreeMap::new(),
        suite,
        arms: vec![fixture.skill.arm.clone()],
        harnesses: vec![setup],
        models: BTreeMap::new(),
        cases: Vec::new(),
        depth: engine::eval_run::RunDepth::Standard,
        cells: engine::eval_run::RunCells::All,
        reused: Vec::new(),
        confirm: ConfirmChanged::No,
        timeout: Duration::from_secs(20),
        budget_usd: None,
        run_budget_usd_micros: None,
        scratch: fixture.folder.path().join("scratch"),
        parallelism: Parallelism::ONE_PER_HARNESS,
        judge: None,
        expected_trial_tokens: None,
    };
    let report = run_eval(
        &request,
        &lookup,
        &NeverPause,
        &AtomicBool::new(false),
        &mut |_| {},
    );
    let ran: Vec<(&str, u32, bool)> = report
        .trials
        .iter()
        .map(|trial| {
            (
                trial.case_id.as_str(),
                trial.trial_no,
                trial.outcome == TrialOutcome::Pass,
            )
        })
        .collect();
    assert_eq!(
        ran,
        [
            ("asks", 1, false),
            ("asks", 2, true),
            ("unrelated", 1, false),
            ("unrelated", 2, false),
            ("asks", 3, false),
        ]
    );
    Ok(())
}

/// The run says which harness refused which model.
#[test]
fn a_model_the_harness_does_not_know_stops_the_run() -> TestResult {
    let fixture = skill()?;
    let setup = fake_harness(fixture.folder.path(), &printing(&[INIT, UNKNOWN_MODEL]))?;
    let suite = fixture.skill.suite.clone().ok_or("the fixture has tests")?;
    let request = EvalRunRequest {
        efforts: BTreeMap::new(),
        suite,
        arms: vec![fixture.skill.arm.clone()],
        harnesses: vec![setup],
        models: BTreeMap::from([(HarnessId::ClaudeCode, "sonet".to_owned())]),
        cases: Vec::new(),
        depth: engine::eval_run::RunDepth::Standard,
        cells: engine::eval_run::RunCells::All,
        reused: Vec::new(),
        confirm: ConfirmChanged::No,
        timeout: Duration::from_secs(20),
        budget_usd: None,
        run_budget_usd_micros: None,
        scratch: fixture.folder.path().join("scratch"),
        parallelism: Parallelism::ONE_PER_HARNESS,
        judge: None,
        expected_trial_tokens: None,
    };
    let report = run_eval(
        &request,
        &lookup,
        &NeverPause,
        &AtomicBool::new(false),
        &mut |_| {},
    );
    assert_eq!(report.trials.len(), 1, "no trial after the refused one");
    assert!(matches!(
        &report.trials[0].outcome,
        TrialOutcome::Infrastructure {
            reason: InfrastructureReason::UnknownModel { message }
        } if message.contains("(sonet)")
    ));
    assert_eq!(
        report.model_refusal(),
        Some(engine::eval_run::ModelRefusal {
            harness: HarnessId::ClaudeCode,
            model: "sonet".to_owned(),
        })
    );
    Ok(())
}

struct NotedWaits {
    budget: std::sync::atomic::AtomicU64,
    waited: std::sync::Mutex<Vec<RunPause>>,
}

impl NotedWaits {
    fn new(budget: u64) -> Self {
        Self {
            budget: std::sync::atomic::AtomicU64::new(budget),
            waited: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn waited(&self) -> Vec<RunPause> {
        self.waited
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl RunWaits for NotedWaits {
    fn now_ms(&self) -> i64 {
        1_000
    }

    fn budget(&self) -> Option<std::num::NonZeroU64> {
        std::num::NonZeroU64::new(self.budget.load(Ordering::Relaxed))
    }

    fn pauses_on(&self, _pause: &RunPause) -> bool {
        true
    }

    fn wait(&self, pause: &RunPause, _cancel: &AtomicBool) {
        if let RunPause::Budget { used } = pause {
            self.budget.store(used + 1_000, Ordering::Relaxed);
        }
        self.waited
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(pause.clone());
    }
}

fn refusing_first(fixture: &Fixture, refused: usize, refusal: &[&str]) -> TestResult<HarnessSetup> {
    let count = fixture.folder.path().join("calls");
    let body = format!(
        "n=$(( $(cat '{count}' 2>/dev/null || echo 0) + 1 ))\necho $n > '{count}'\nif [ $n -le {refused} ]; then\n{}\nexit 1\nfi\n{}",
        printing(refusal),
        printing(&[INIT, LOAD, RESULT]),
        count = count.display(),
    );
    fake_harness(fixture.folder.path(), &body)
}

fn noted_run(
    request: &EvalRunRequest,
    waits: &dyn RunWaits,
) -> (engine::eval_run::EvalRunReport, Vec<String>) {
    let mut noted = Vec::new();
    let report = run_eval(
        request,
        &lookup,
        waits,
        &AtomicBool::new(false),
        &mut |progress| {
            noted.push(match progress {
                EvalProgress::Planned { .. } => return,
                EvalProgress::TrialStarted {
                    number, case_id, ..
                } => {
                    format!("started {number} {case_id}")
                }
                EvalProgress::TrialFinished { record, .. } => {
                    format!("finished {}", record.case_id)
                }
                EvalProgress::Paused(pause) => format!("paused {pause:?}"),
                EvalProgress::Resumed => "resumed".to_owned(),
            });
        },
    );
    (report, noted)
}

#[test]
fn a_usage_limit_pauses_the_run_and_runs_the_refused_trial_again() -> TestResult {
    let fixture = skill()?;
    let limited = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1800000000}}"#;
    let refused = r#"{"type":"result","subtype":"success","is_error":true,"result":"You have hit your 5-hour limit"}"#;
    let setup = refusing_first(&fixture, 1, &[INIT, limited, refused])?;
    let request = quick_check(&fixture, vec![setup], 1);
    let waits = NotedWaits::new(0);
    let (report, noted) = noted_run(&request, &waits);
    let pause = RunPause::UsageLimit {
        harness: HarnessId::ClaudeCode,
        resumes_at_ms: 1_800_000_000_000,
    };
    assert_eq!(waits.waited(), std::slice::from_ref(&pause));
    assert_eq!(
        noted,
        [
            "started 1 asks".to_owned(),
            format!("paused {pause:?}"),
            "resumed".to_owned(),
            "finished asks".to_owned(),
            "started 2 unrelated".to_owned(),
            "finished unrelated".to_owned(),
        ]
    );
    assert_eq!(report.trials.len(), 2, "the refused trial isn't kept");
    assert_eq!(report.trials[0].outcome, TrialOutcome::Pass);
    Ok(())
}

/// Signed out mid-run pauses too; a run whose waits don't pause keeps the trial as "not
/// logged in".
#[test]
fn a_sign_out_pauses_the_run_until_it_is_signed_in() -> TestResult {
    let fixture = skill()?;
    let setup = refusing_first(&fixture, 1, &[INIT, NOT_LOGGED_IN])?;
    let request = quick_check(&fixture, vec![setup], 1);
    let waits = NotedWaits::new(0);
    let (report, _) = noted_run(&request, &waits);
    assert_eq!(
        waits.waited(),
        [RunPause::SignedOut {
            harness: HarnessId::ClaudeCode
        }]
    );
    assert_eq!(report.trials.len(), 2);

    let fixture = skill()?;
    let setup = refusing_first(&fixture, 1, &[INIT, NOT_LOGGED_IN])?;
    let request = quick_check(&fixture, vec![setup], 1);
    let (report, _) = noted_run(&request, &NeverPause);
    assert_eq!(
        report.trials[0].outcome,
        TrialOutcome::Infrastructure {
            reason: InfrastructureReason::NotLoggedIn
        }
    );
    Ok(())
}

#[test]
fn the_token_budget_pauses_the_run_before_its_next_trial() -> TestResult {
    let fixture = skill()?;
    let setup = fake_harness(fixture.folder.path(), &printing(&[INIT, REPLY, RESULT]))?;
    let request = quick_check(&fixture, vec![setup], 1);
    // Each trial ends its turn and uses 15 tokens.
    let waits = NotedWaits::new(15);
    let (report, noted) = noted_run(&request, &waits);
    assert_eq!(waits.waited(), [RunPause::Budget { used: 15 }]);
    assert_eq!(
        noted,
        [
            "started 1 asks",
            "finished asks",
            "paused Budget { used: 15 }",
            "resumed",
            "started 2 unrelated",
            "finished unrelated",
        ]
    );
    assert_eq!(report.trials.len(), 2);
    Ok(())
}

/// A harness says whether it is signed in by its spec's check's exit code (Claude Code: `auth
/// status`); one with no check can't say.
#[test]
fn a_harness_says_whether_it_is_signed_in_by_its_check() -> TestResult {
    use super::probe::{SignIn, signed_in};
    let fixture = skill()?;
    let signed_out = fake_harness(fixture.folder.path(), "exit 1")?;
    assert_eq!(signed_in(&signed_out, &lookup), SignIn::SignedOut);
    assert_eq!(
        arguments(fixture.folder.path()),
        ["auth".to_owned(), "status".to_owned()]
    );
    let signed = fake_harness(fixture.folder.path(), "exit 0")?;
    assert_eq!(signed_in(&signed, &lookup), SignIn::SignedIn);
    let pi_spec = harnesses::spec::spec(HarnessId::Pi)
        .headless
        .as_ref()
        .ok_or("Pi has a headless spec")?;
    let unchecked = HarnessSetup {
        spec: pi_spec,
        ..signed
    };
    assert_eq!(signed_in(&unchecked, &lookup), SignIn::Unknown);
    Ok(())
}

/// A check that never answered says nothing about the login: one that hung, and one whose
/// interpreter (`env node`) isn't there.
#[test]
fn a_sign_in_check_that_does_not_answer_is_not_a_sign_out() -> TestResult {
    use super::probe::{SignIn, signed_in, signed_in_within};
    let fixture = skill()?;
    let hung = fake_harness(fixture.folder.path(), "exec sleep 60")?;
    assert_eq!(
        signed_in_within(&hung, &lookup, Duration::from_millis(200)),
        SignIn::Unknown
    );
    for status in [126, 127] {
        let unrunnable = fake_harness(fixture.folder.path(), &format!("exit {status}"))?;
        assert_eq!(signed_in(&unrunnable, &lookup), SignIn::Unknown, "{status}");
    }
    Ok(())
}

#[test]
fn a_question_answered_without_end_is_stopped() -> TestResult {
    let folder = TempDir::new()?;
    let setup = fake_harness(
        folder.path(),
        "exec yes \"$(head -c 100000 /dev/zero | tr '\\0' y)\"",
    )?;
    let judge = super::helper::EvalHelper {
        harness: HarnessId::ClaudeCode,
        command: setup.command,
        model: "haiku".to_owned(),
        effort: None,
    };
    let answer = judge.ask(
        "{}",
        "?",
        Duration::from_secs(60),
        &lookup,
        &AtomicBool::new(false),
    );
    assert!(
        matches!(
            answer,
            Err(super::helper::HelperError::NoStructuredOutput { .. })
        ),
        "{answer:?}"
    );
    Ok(())
}

/// A judge, a sign-in check and the model list use the login trials use, wherever `CODEX_HOME`
/// keeps it.
#[test]
fn every_child_with_the_users_login_gets_the_folder_it_is_in() -> TestResult {
    let folder = TempDir::new()?;
    let record = folder.path().join("record");
    let mut setup = fake_harness(
        folder.path(),
        &format!("echo \"$CODEX_HOME\" >> '{}'", record.display()),
    )?;
    setup.harness = HarnessId::Codex;
    setup.spec = harnesses::spec::spec(HarnessId::Codex)
        .headless
        .as_ref()
        .ok_or("Codex has a headless spec")?;
    let env = |name: &str| match name {
        "CODEX_HOME" => Some("/Users/me/codex-work".into()),
        name => lookup(name),
    };
    let judge = super::helper::EvalHelper {
        harness: HarnessId::Codex,
        command: setup.command.clone(),
        model: "gpt-5".to_owned(),
        effort: None,
    };
    let never = AtomicBool::new(false);
    // Only what each child was given matters: the fake answers none of them.
    let _ = judge.ask("{}", "?", Duration::from_secs(20), &env, &never);
    let _ = super::probe::signed_in(&setup, &env);
    let _ = super::catalog::model_catalog(&setup, &env);
    assert_eq!(
        fs::read_to_string(&record)?,
        "/Users/me/codex-work\n".repeat(3)
    );
    Ok(())
}

#[test]
fn only_a_trigger_trial_caps_its_turns() -> TestResult {
    let fixture = skill_with(&[
        ("evals/writes/prompt.md", "Write a haiku about rain."),
        (
            "evals/writes/graders/file.md",
            "---\ntype: file_exists\npath: poem.md\n---\n",
        ),
    ])?;
    let setup = fake_harness(fixture.folder.path(), "")?;
    let suite = fixture
        .skill
        .suite
        .as_ref()
        .ok_or("the fixture has tests")?;
    let arguments = |case: &str| -> TestResult<Vec<String>> {
        let case = suite
            .case(&CaseId::try_new(case)?)
            .ok_or("the case exists")?;
        let request = TrialRequest {
            effort: None,
            setup: &setup,
            case,
            arm: &fixture.skill.arm,
            model: None,
            timeout: Duration::from_secs(20),
            budget_usd: None,
            scratch: fixture.folder.path(),
            env: &lookup,
            judge: None,
            mcp: None,
        };
        Ok(super::trial::harness_arguments(
            &request,
            Path::new("/trial/ws"),
            Path::new("/trial/home"),
            None,
            None,
        ))
    };
    let capped = |arguments: &[String]| {
        arguments
            .windows(2)
            .any(|pair| pair == ["--max-turns", "2"])
    };
    assert!(capped(&arguments("asks")?));
    let task = arguments("writes")?;
    assert!(!capped(&task) && !task.iter().any(|argument| argument == "--max-turns"));
    Ok(())
}

#[test]
fn a_filled_placeholder_is_never_filled_again() -> TestResult {
    let fixture = skill()?;
    let mut setup = fake_harness(fixture.folder.path(), "")?;
    // The workspace placeholder, spelled so it can't read as a format argument.
    let mut spec = setup.spec.clone();
    spec.workspace_args = vec!["-C".to_owned(), concat!("{", "workspace}").to_owned()];
    setup.spec = Box::leak(Box::new(spec));
    let suite = fixture
        .skill
        .suite
        .as_ref()
        .ok_or("the fixture has tests")?;
    let case = suite
        .case(&CaseId::try_new("asks")?)
        .ok_or("the case exists")?;
    let request = TrialRequest {
        effort: None,
        setup: &setup,
        case,
        arm: &fixture.skill.arm,
        model: Some("haiku"),
        timeout: Duration::from_secs(20),
        budget_usd: None,
        scratch: fixture.folder.path(),
        env: &lookup,
        judge: None,
        mcp: None,
    };
    // A workspace whose path holds `{model}` and `{plugin}` keeps them as written.
    let workspace = Path::new("/trials/{model}/{plugin}");
    let arguments = super::trial::harness_arguments(
        &request,
        workspace,
        Path::new("/trials/home"),
        Some(Path::new("/trials/plugin")),
        None,
    );
    let named = arguments
        .iter()
        .position(|argument| argument == "-C")
        .ok_or("the workspace is named")?;
    assert_eq!(arguments[named + 1], "/trials/{model}/{plugin}");
    assert!(
        arguments
            .windows(2)
            .any(|pair| pair == ["--model", "haiku"]),
        "{arguments:?}"
    );
    Ok(())
}

#[test]
fn the_effort_is_passed_only_when_chosen() -> TestResult {
    let fixture = skill()?;
    let mut setup = fake_harness(fixture.folder.path(), "")?;
    let mut spec = setup.spec.clone();
    spec.effort_args = vec!["--effort".to_owned(), concat!("{", "effort}").to_owned()];
    setup.spec = Box::leak(Box::new(spec));
    let suite = fixture
        .skill
        .suite
        .as_ref()
        .ok_or("the fixture has tests")?;
    let case = suite
        .case(&CaseId::try_new("asks")?)
        .ok_or("the case exists")?;
    let arguments = |effort| {
        let request = TrialRequest {
            setup: &setup,
            case,
            arm: &fixture.skill.arm,
            model: None,
            effort,
            timeout: Duration::from_secs(20),
            budget_usd: None,
            scratch: fixture.folder.path(),
            env: &lookup,
            judge: None,
            mcp: None,
        };
        super::trial::harness_arguments(
            &request,
            Path::new("/trials/ws"),
            Path::new("/trials/home"),
            None,
            None,
        )
    };
    let high = arguments(Some("high"));
    assert!(
        high.windows(2).any(|pair| pair == ["--effort", "high"]),
        "{high:?}"
    );
    let default = arguments(None);
    assert!(
        !default.iter().any(|argument| argument == "--effort"),
        "{default:?}"
    );
    Ok(())
}

#[test]
fn an_acp_trial_runs_the_handshake_and_grades_the_load() -> TestResult {
    let fixture = skill()?;
    let script = fixture.folder.path().join("fake-acp");
    fs::write(
        &script,
        r#"#!/bin/sh
read -r _initialize
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"authMethods":[{"id":"cursor_login"}]}}'
read -r _authenticate
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{}}'
read -r _session
printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"sessionId":"s1"}}'
read -r _prompt
printf '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"t1","kind":"read","title":"Read","locations":[{"path":"%s/.cursor/skills/haiku-writer/SKILL.md"}]}}}\n' "$HOME"
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Rain"}}}}'
printf '%s\n' '{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}'
sleep 30
"#,
    )?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    let spec = harnesses::spec::spec(HarnessId::Cursor)
        .headless
        .as_ref()
        .ok_or("Cursor has a headless spec")?;
    let setup = HarnessSetup {
        harness: HarnessId::Cursor,
        spec,
        command: script,
        version: "2026.07.13".to_owned(),
        user_configuration: None,
    };
    // An agent stays up after its turn; the trial stops it rather than waiting for it to exit.
    let started = Instant::now();
    assert_eq!(
        trial(
            &fixture,
            &setup,
            "asks",
            Duration::from_secs(20),
            &AtomicBool::new(false)
        )?,
        TrialOutcome::Pass
    );
    assert_eq!(
        trial(
            &fixture,
            &setup,
            "unrelated",
            Duration::from_secs(20),
            &AtomicBool::new(false)
        )?,
        TrialOutcome::Fail {
            failed: vec![domain::eval_result::GraderFailure {
                check: "the skill doesn't load".to_owned(),
                observed: "the skill loaded".to_owned(),
            }]
        }
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the trials waited for the agent to exit"
    );
    Ok(())
}

/// `process` against `sh -c` children. A child that would hang the test blocks on a fifo or a
/// full pipe, and [`within`] bounds the call, so a regression fails as a missed deadline.
mod process_supervision {
    use std::process::Command;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use tempfile::TempDir;

    use harnesses::trial::Next;

    use super::TestResult;

    use crate::process::{self, Ending, MAX_LINE_BYTES, Reply, Stdin};

    /// Far above any deadline under test; only a regression gets near it.
    const GUARD: Duration = Duration::from_secs(10);
    const BIG: usize = 1024 * 1024;

    fn sh(body: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(body);
        command
    }

    fn fifo(folder: &TempDir) -> TestResult<std::path::PathBuf> {
        let path = folder.path().join("fifo");
        let made = Command::new("mkfifo").arg(&path).status()?;
        assert!(made.success(), "mkfifo");
        Ok(path)
    }

    fn pid_in(folder: &TempDir) -> Option<i32> {
        std::fs::read_to_string(folder.path().join("pid"))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    fn kill_recorded_group(folder: &TempDir) {
        if let Some(pid) = pid_in(folder).and_then(rustix::process::Pid::from_raw) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }

    fn gone(pid: i32) -> bool {
        Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .is_ok_and(|output| {
                let state = String::from_utf8_lossy(&output.stdout);
                state.trim().is_empty() || state.trim_start().starts_with('Z')
            })
    }

    fn within<T: Send>(unstick: impl FnOnce(), work: impl FnOnce() -> T + Send) -> Option<T> {
        std::thread::scope(|scope| {
            let (sender, receiver) = std::sync::mpsc::channel();
            scope.spawn(move || {
                let _ = sender.send(work());
            });
            receiver.recv_timeout(GUARD).ok().or_else(|| {
                unstick();
                None
            })
        })
    }

    #[test]
    fn a_child_that_closes_stdout_but_keeps_running_still_times_out() -> TestResult {
        let folder = TempDir::new()?;
        let fifo = fifo(&folder)?;
        let mut command = sh(&format!(
            "echo $$ > '{}'; exec >&-; read _ < '{}'",
            folder.path().join("pid").display(),
            fifo.display()
        ));
        let never = AtomicBool::new(false);
        let finished = within(
            || kill_recorded_group(&folder),
            || {
                process::run(
                    &mut command,
                    Stdin::Null,
                    Duration::from_millis(300),
                    &never,
                    |_| Next::Continue,
                )
            },
        );
        let finished = finished.ok_or("run waited past its deadline")??;
        assert_eq!(finished.ending, Ending::TimedOut);
        let pid = pid_in(&folder).ok_or("the child recorded its pid")?;
        assert!(gone(pid), "the child {pid} is killed");
        Ok(())
    }

    #[test]
    fn a_child_that_exits_leaves_no_straggler_and_keeps_its_status() -> TestResult {
        let folder = TempDir::new()?;
        let fifo = fifo(&folder)?;
        let mut command = sh(&format!(
            "(read _ < '{}') >/dev/null 2>&1 & echo $! > '{}'; exit 4",
            fifo.display(),
            folder.path().join("pid").display()
        ));
        let never = AtomicBool::new(false);
        let finished = within(
            || kill_recorded_group(&folder),
            || process::run(&mut command, Stdin::Null, GUARD, &never, |_| Next::Continue),
        )
        .ok_or("run returned")??;
        assert_eq!(
            (
                finished.ending,
                finished.status.and_then(|status| status.code())
            ),
            (Ending::Exited, Some(4))
        );
        let straggler = pid_in(&folder).ok_or("the straggler's pid")?;
        let left = !gone(straggler);
        if left {
            let _ = Command::new("kill")
                .args(["-9", &straggler.to_string()])
                .status();
        }
        assert!(!left, "the straggler {straggler} is killed");
        Ok(())
    }

    #[test]
    fn a_process_left_holding_stdout_does_not_delay_the_end() -> TestResult {
        // Without a line ending, the last line is whole only once nothing holds stdout.
        let mut command = sh("echo first; sleep 60 & printf last; exit 4");
        let mut read = Vec::new();
        let finished = process::run(
            &mut command,
            Stdin::Null,
            GUARD,
            &AtomicBool::new(false),
            |line| {
                read.push(line.to_owned());
                Next::Continue
            },
        )?;
        assert_eq!(
            (
                finished.ending,
                finished.status.and_then(|status| status.code())
            ),
            (Ending::Exited, Some(4))
        );
        assert_eq!(read, ["first", "last"]);
        Ok(())
    }

    #[test]
    fn stderr_past_the_cap_is_drained_not_cut_off() -> TestResult {
        let mut command = sh(&format!("head -c {BIG} /dev/zero >&2 || exit 9"));
        let finished = process::run(
            &mut command,
            Stdin::Null,
            GUARD,
            &AtomicBool::new(false),
            |_| Next::Continue,
        )?;
        assert_eq!(
            (
                finished.ending,
                finished.status.and_then(|status| status.code()),
                finished.stderr.len()
            ),
            (Ending::Exited, Some(0), 16 * 1024)
        );
        Ok(())
    }

    fn writes_before_reading(folder: &TempDir) -> Command {
        sh(&format!(
            "echo $$ > '{}'; head -c {BIG} /dev/zero | tr '\\0' x; echo; head -n 1 > /dev/null; echo end",
            folder.path().join("pid").display()
        ))
    }

    #[test]
    fn a_large_prompt_to_a_child_that_writes_first_does_not_deadlock() -> TestResult {
        let folder = TempDir::new()?;
        let mut command = writes_before_reading(&folder);
        let prompt = vec![b'p'; BIG];
        let never = AtomicBool::new(false);
        let mut last = String::new();
        let finished = within(
            || kill_recorded_group(&folder),
            || {
                process::run(&mut command, Stdin::Once(&prompt), GUARD, &never, |line| {
                    line.clone_into(&mut last);
                    Next::Continue
                })
            },
        )
        .ok_or("run deadlocked writing the prompt")??;
        assert_eq!((finished.ending, last.as_str()), (Ending::Exited, "end"));
        Ok(())
    }

    #[test]
    fn a_large_first_message_to_a_conversation_does_not_deadlock() -> TestResult {
        let folder = TempDir::new()?;
        let mut command = writes_before_reading(&folder);
        let first = vec!["p".repeat(BIG)];
        let never = AtomicBool::new(false);
        let mut last = String::new();
        let finished = within(
            || kill_recorded_group(&folder),
            || {
                process::run(
                    &mut command,
                    Stdin::Conversation(first),
                    GUARD,
                    &never,
                    |line| {
                        line.clone_into(&mut last);
                        Reply::default()
                    },
                )
            },
        )
        .ok_or("run deadlocked writing a conversation's first message")??;
        assert_eq!((finished.ending, last.as_str()), (Ending::Exited, "end"));
        Ok(())
    }

    #[test]
    fn a_line_past_the_cap_is_cut_and_counted() -> TestResult {
        let mut command = sh(&format!(
            "head -c {} /dev/zero | tr '\\0' x; echo; echo end",
            MAX_LINE_BYTES + 10
        ));
        let mut lengths = Vec::new();
        let finished = process::run(
            &mut command,
            Stdin::Null,
            GUARD,
            &AtomicBool::new(false),
            |line| {
                lengths.push(line.len());
                Next::Continue
            },
        )?;
        assert_eq!((lengths, finished.cut_lines), (vec![MAX_LINE_BYTES, 3], 1));
        Ok(())
    }

    #[test]
    fn a_conversation_writes_each_reply_and_stops_when_asked() -> TestResult {
        // Echoes each stdin line back, prefixed, until stdin closes.
        let mut command = sh("while read -r line; do echo \"got $line\"; done");
        let mut heard = Vec::new();
        let finished = process::run(
            &mut command,
            Stdin::Conversation(vec!["one".to_owned()]),
            GUARD,
            &AtomicBool::new(false),
            |line| {
                heard.push(line.to_owned());
                if heard.len() == 1 {
                    Reply {
                        next: Next::Continue,
                        send: vec!["two".to_owned()],
                    }
                } else {
                    Next::Stop.into()
                }
            },
        )?;
        assert_eq!(
            (finished.ending, heard),
            (
                Ending::StoppedEarly,
                vec!["got one".to_owned(), "got two".to_owned()]
            )
        );
        Ok(())
    }

    #[test]
    fn a_panic_while_reading_kills_the_child() -> TestResult {
        let folder = TempDir::new()?;
        let fifo = fifo(&folder)?;
        let mut command = sh(&format!(
            "echo $$ > '{}'; echo hi; read _ < '{}'",
            folder.path().join("pid").display(),
            fifo.display()
        ));
        let never = AtomicBool::new(false);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            process::run(&mut command, Stdin::Null, GUARD, &never, |_| -> Next {
                panic!("the parser failed")
            })
        }));
        assert_eq!(
            super::panic_message(result).as_deref(),
            Some("the parser failed"),
            "the panic reaches the caller"
        );
        let pid = pid_in(&folder).ok_or("the child recorded its pid")?;
        let left = !gone(pid);
        if left {
            kill_recorded_group(&folder);
        }
        assert!(!left, "the child {pid} is killed");
        Ok(())
    }
}

#[test]
fn a_panicking_trial_leaves_no_scratch_folder() -> TestResult {
    let fixture = skill()?;
    let setup = fake_harness(fixture.folder.path(), &printing(&[INIT, RESULT]))?;
    let suite = fixture
        .skill
        .suite
        .as_ref()
        .ok_or("the fixture has tests")?;
    let case = suite
        .case(&CaseId::try_new("asks")?)
        .ok_or("the case exists")?;
    let scratch = fixture.folder.path().join("scratch");
    let panicking = |_: &str| -> Option<OsString> { panic!("the environment lookup failed") };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_trial(
            &TrialRequest {
                effort: None,
                setup: &setup,
                case,
                arm: &fixture.skill.arm,
                model: None,
                timeout: Duration::from_secs(20),
                budget_usd: None,
                scratch: &scratch,
                env: &panicking,
                judge: None,
                mcp: None,
            },
            &AtomicBool::new(false),
        )
    }));
    assert_eq!(
        panic_message(result).as_deref(),
        Some("the environment lookup failed"),
        "the panic reaches the caller"
    );
    assert_eq!(fs::read_dir(&scratch)?.count(), 0);
    Ok(())
}

/// The message a caught panic carried, if it panicked with one.
fn panic_message<T>(caught: std::thread::Result<T>) -> Option<String> {
    let payload = caught.err()?;
    payload
        .downcast_ref::<&str>()
        .map(|message| (*message).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
}

#[test]
fn a_judge_that_cannot_answer_leaves_the_trial_not_judged() -> TestResult {
    let fixture = skill_with(&[
        ("evals/judged/prompt.md", "Write a haiku about rain."),
        (
            "evals/judged/graders/good.md",
            "---\ntype: llm\ncriteria: the reply is a haiku\n---\n",
        ),
    ])?;
    let setup = fake_harness(fixture.folder.path(), &printing(&[INIT, REPLY, RESULT]))?;
    let judge = super::helper::EvalHelper {
        harness: HarnessId::ClaudeCode,
        command: fixture.folder.path().join("missing-claude"),
        model: "haiku".to_owned(),
        effort: None,
    };
    let suite = fixture
        .skill
        .suite
        .as_ref()
        .ok_or("the fixture has tests")?;
    let case = suite
        .case(&CaseId::try_new("judged")?)
        .ok_or("the case exists")?;
    let run = run_trial(
        &TrialRequest {
            effort: None,
            setup: &setup,
            case,
            arm: &fixture.skill.arm,
            model: None,
            timeout: Duration::from_secs(20),
            budget_usd: None,
            scratch: &fixture.folder.path().join("scratch"),
            env: &lookup,
            judge: Some(&judge),
            mcp: None,
        },
        &AtomicBool::new(false),
    );
    assert_eq!(
        run.outcome,
        TrialOutcome::Infrastructure {
            reason: InfrastructureReason::NotJudged {
                criterion: "the reply is a haiku".to_owned()
            }
        }
    );
    Ok(())
}

#[test]
fn a_binary_or_large_file_a_command_wrote_exists() -> TestResult {
    let fixture = skill_with(&[
        ("evals/writes/prompt.md", "Draw a chart."),
        (
            "evals/writes/graders/binary.md",
            "---\ntype: file_exists\npath: out/chart.png\n---\n",
        ),
        (
            "evals/writes/graders/large.md",
            "---\ntype: file_exists\npath: data.csv\n---\n",
        ),
        ("evals/misses/prompt.md", "Draw a chart."),
        (
            "evals/misses/graders/file.md",
            "---\ntype: file_exists\npath: chart.pdf\n---\n",
        ),
    ])?;
    let body = format!(
        "mkdir -p out\nprintf '\\377\\330' > out/chart.png\nhead -c 300000 /dev/zero | tr '\\0' a > data.csv\n{}",
        printing(&[INIT, REPLY, RESULT])
    );
    let setup = fake_harness(fixture.folder.path(), &body)?;
    let suite = fixture
        .skill
        .suite
        .as_ref()
        .ok_or("the fixture has tests")?;
    let run = |case: &str| -> TestResult<TrialOutcome> {
        let case = suite
            .case(&CaseId::try_new(case)?)
            .ok_or("the case exists")?;
        Ok(run_trial(
            &TrialRequest {
                effort: None,
                setup: &setup,
                case,
                arm: &fixture.skill.arm,
                model: None,
                timeout: Duration::from_secs(20),
                budget_usd: None,
                scratch: &fixture.folder.path().join("scratch"),
                env: &lookup,
                judge: None,
                mcp: None,
            },
            &AtomicBool::new(false),
        )
        .outcome)
    };
    assert_eq!(run("writes")?, TrialOutcome::Pass);
    assert!(matches!(run("misses")?, TrialOutcome::Fail { .. }));
    Ok(())
}

#[test]
fn the_judge_runs_only_when_every_other_grader_passed() -> TestResult {
    let fixture = skill_with(&[
        ("evals/failed/prompt.md", "Write a haiku about rain."),
        (
            "evals/failed/graders/good.md",
            "---\ntype: llm\ncriteria: the reply is a haiku\n---\n",
        ),
        (
            "evals/failed/graders/file.md",
            "---\ntype: file_exists\npath: poem.md\n---\n",
        ),
        ("evals/passed/prompt.md", "Write a haiku about rain."),
        (
            "evals/passed/graders/good.md",
            "---\ntype: llm\ncriteria: the reply is a haiku\n---\n",
        ),
    ])?;
    let setup = fake_harness(fixture.folder.path(), &printing(&[INIT, REPLY, RESULT]))?;
    // The judge counts its calls and gives no answer.
    let calls = fixture.folder.path().join("judge-calls");
    let judge_command = fixture.folder.path().join("fake-judge");
    fs::write(
        &judge_command,
        format!("#!/bin/sh\necho call >> '{}'\nexit 1\n", calls.display()),
    )?;
    fs::set_permissions(&judge_command, fs::Permissions::from_mode(0o755))?;
    let judge = super::helper::EvalHelper {
        harness: HarnessId::ClaudeCode,
        command: judge_command,
        model: "haiku".to_owned(),
        effort: None,
    };
    let suite = fixture
        .skill
        .suite
        .as_ref()
        .ok_or("the fixture has tests")?;
    let run = |case: &str| -> TestResult<TrialOutcome> {
        let case = suite
            .case(&CaseId::try_new(case)?)
            .ok_or("the case exists")?;
        Ok(run_trial(
            &TrialRequest {
                effort: None,
                setup: &setup,
                case,
                arm: &fixture.skill.arm,
                model: None,
                timeout: Duration::from_secs(20),
                budget_usd: None,
                scratch: &fixture.folder.path().join("scratch"),
                env: &lookup,
                judge: Some(&judge),
                mcp: None,
            },
            &AtomicBool::new(false),
        )
        .outcome)
    };
    let judge_calls = || fs::read_to_string(&calls).map_or(0, |text| text.lines().count());

    assert!(
        matches!(run("failed")?, TrialOutcome::Fail { failed } if failed.len() == 1),
        "the file grader failed it; the judge's criterion isn't listed"
    );
    assert_eq!(judge_calls(), 0, "a failed trial costs no judge call");

    assert_eq!(
        run("passed")?,
        TrialOutcome::Infrastructure {
            reason: InfrastructureReason::NotJudged {
                criterion: "the reply is a haiku".to_owned()
            }
        }
    );
    assert_eq!(judge_calls(), 1);
    Ok(())
}

#[test]
fn a_long_transcript_is_cut_without_holes() -> TestResult {
    let fixture = skill()?;
    let filler = "x".repeat(600 * 1024);
    let body = format!(
        "{}\nprintf '%s\\n' '{filler}'\nprintf '%s\\n' '{filler}'\n{}",
        printing(&[INIT]),
        printing(&[REPLY, RESULT])
    );
    let setup = fake_harness(fixture.folder.path(), &body)?;
    let suite = fixture
        .skill
        .suite
        .as_ref()
        .ok_or("the fixture has tests")?;
    let case = suite
        .case(&CaseId::try_new("unrelated")?)
        .ok_or("the case exists")?;
    let run = run_trial(
        &TrialRequest {
            effort: None,
            setup: &setup,
            case,
            arm: &fixture.skill.arm,
            model: None,
            timeout: Duration::from_secs(20),
            budget_usd: None,
            scratch: &fixture.folder.path().join("scratch"),
            env: &lookup,
            judge: None,
            mcp: None,
        },
        &AtomicBool::new(false),
    );
    let transcript = String::from_utf8(run.transcript)?;
    assert!(transcript.starts_with(INIT), "{}", &transcript[..80]);
    assert!(
        !transcript.contains("Rain on the window"),
        "nothing after the cut is kept"
    );
    assert!(transcript.ends_with("[kitling] transcript truncated at 1048576 bytes\n"));
    assert_eq!(
        run.outcome,
        TrialOutcome::Pass,
        "events are read past the cut"
    );
    Ok(())
}

fn fake_mcp_harness(folder: &Path, body: &str) -> TestResult<HarnessSetup> {
    let copy = folder.join("mcp-config-copy.json");
    fake_harness(
        folder,
        &format!(
            "previous=''\nfor argument in \"$@\"; do\n  if [ \"$previous\" = --mcp-config ]; then cp \"$argument\" '{}'; fi\n  previous=\"$argument\"\ndone\n{body}",
            copy.display()
        ),
    )
}

fn kitling_server(sandbox: &Path) -> super::mcp::McpServer {
    super::mcp::McpServer {
        name: "kitling".to_owned(),
        command: PathBuf::from("/opt/kitling/bin/kitling"),
        args: vec![
            "--library".to_owned(),
            sandbox.join("library").display().to_string(),
            "mcp".to_owned(),
        ],
        env: std::collections::BTreeMap::from([(
            "HOME".to_owned(),
            sandbox.join("home").display().to_string(),
        )]),
    }
}

fn mcp_trial(
    setup: &HarnessSetup,
    server: &super::mcp::McpServer,
    scratch: &Path,
    timeout: Duration,
) -> super::mcp::McpTrialRun {
    super::mcp::run_mcp_trial(
        &super::mcp::McpTrialRequest {
            effort: None,
            setup,
            prompt: "Which agent runs Playwright? Answer with the slug and nothing else.",
            server,
            model: Some("claude-haiku-4-5"),
            timeout,
            budget_usd: Some("0.50"),
            scratch,
            env: &lookup,
        },
        &AtomicBool::new(false),
    )
}

#[test]
fn an_mcp_trial_counts_the_servers_calls_and_errors_and_names_only_that_server() -> TestResult {
    let folder = TempDir::new()?;
    let sandbox = folder.path().join("sandbox");
    let scratch = folder.path().join("scratch");
    let setup = fake_mcp_harness(
        folder.path(),
        &printing(&[
            INIT,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"mcp__kitling__resource_list","input":{"kind":"agent"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"limit is at least 1"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"mcp__kitling__resource_list","input":{"kind":"agent","limit":20}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","content":"[]"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t3","name":"ToolSearch","input":{}}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"e2e-runner"}]}}"#,
            RESULT,
        ]),
    )?;
    let server = kitling_server(&sandbox);
    let run = mcp_trial(&setup, &server, &scratch, Duration::from_secs(20));
    assert_eq!(run.infrastructure, None);
    assert_eq!(run.answer, "e2e-runner");
    assert_eq!((run.tool_calls, run.tool_errors), (2, 1));
    assert_eq!(
        (run.metrics.input_tokens, run.metrics.output_tokens),
        (Some(10), Some(5))
    );

    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(folder.path().join("mcp-config-copy.json"))?)?;
    assert_eq!(
        config,
        server.config(),
        "the config names exactly the one server"
    );
    assert!(
        !config.to_string().contains("/nonexistent-home"),
        "the server gets its sandbox HOME, never the user's: {config}"
    );

    let arguments = arguments(folder.path());
    let position = |flag: &str| arguments.iter().position(|argument| argument == flag);
    assert!(position("--strict-mcp-config").is_some(), "{arguments:?}");
    let allowed = position("--allowedTools").ok_or("--allowedTools is passed")?;
    assert_eq!(
        arguments[allowed + 1],
        "mcp__kitling",
        "only the server under eval is allowed, never every tool"
    );
    let config_flag = position("--mcp-config").ok_or("--mcp-config is passed")?;
    assert!(
        config_flag < position("--").ok_or("the prompt follows --")?,
        "{arguments:?}"
    );
    assert!(
        !Path::new(&arguments[config_flag + 1]).exists(),
        "the config lived in the trial folder, which is gone"
    );
    assert_eq!(fs::read_dir(&scratch)?.count(), 0);
    Ok(())
}

#[test]
fn an_mcp_trial_past_its_deadline_fails_as_unfinished_and_leaves_nothing() -> TestResult {
    let folder = TempDir::new()?;
    let scratch = folder.path().join("scratch");
    let setup = fake_mcp_harness(folder.path(), &format!("{}\nsleep 30", printing(&[INIT])))?;
    let started = Instant::now();
    let run = mcp_trial(
        &setup,
        &kitling_server(&folder.path().join("sandbox")),
        &scratch,
        STARTED_TIMEOUT,
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(run.infrastructure, None);
    assert_eq!(run.unfinished.as_deref(), Some("didn't finish within 1 s"));
    assert_eq!(fs::read_dir(&scratch)?.count(), 0);
    Ok(())
}

#[test]
fn an_mcp_trial_runs_only_in_claude_code() -> TestResult {
    let folder = TempDir::new()?;
    let mut setup = fake_mcp_harness(folder.path(), "exit 0")?;
    setup.harness = HarnessId::Codex;
    let run = mcp_trial(
        &setup,
        &kitling_server(folder.path()),
        &folder.path().join("scratch"),
        Duration::from_secs(20),
    );
    assert!(
        matches!(run.infrastructure, Some(InfrastructureReason::Setup { .. })),
        "{run:?}"
    );
    assert!(!folder.path().join("args").exists(), "nothing was started");
    Ok(())
}

fn usage_listing_tokens(entrypoint_path: &str, rendered: &str) -> Option<u64> {
    let listing =
        harnesses::discovery::candidate_metadata::rendered_listing_text(entrypoint_path, rendered);
    engine::insights::token_footprint::estimate_listing_footprint(
        domain::resource::ResourceKind::Skill,
        rendered,
        listing.as_deref(),
    )
    .map(|footprint| footprint.listing_tokens)
}

/// Idle tokens count the listing usage counts, as delivered: delivery adds a missing `name` (the
/// slug) and `description` before a harness lists the Skill.
#[test]
fn idle_tokens_count_the_delivered_listing() -> TestResult {
    let fixture = skill()?;
    let ArmInput::Revision {
        revision_id,
        resource,
        bundle,
    } = fixture.skill.arm
    else {
        return Err("the fixture is a Revision".into());
    };
    let body = "# Haiku\n\nWrite three lines.\n";
    let completed = format!(
        "---\nname: {}\ndescription: {}\n---\n\n{body}",
        resource.slug.as_str(),
        resource.description
    );
    let own = resource.entrypoint_content.clone();
    for (content, delivered) in [(own.clone(), own), (body.to_owned(), completed)] {
        let mut fields = (**resource).clone();
        fields.entrypoint_content = content;
        let arm = ArmInput::Revision {
            revision_id: revision_id.clone(),
            resource: Box::new(domain::resource::Resource::try_from_fields(fields)?),
            bundle: bundle.clone(),
        };
        let facts = super::arm::revision_facts(&arm).ok_or("a Revision has facts")?;
        let expected = usage_listing_tokens(&resource.entrypoint_path, &delivered);
        assert!(expected.is_some(), "{delivered}");
        assert_eq!(facts.idle_tokens, expected, "{delivered}");
    }
    Ok(())
}

/// With trials at once, a trial reserves the tokens it is expected to use before it starts:
/// one that would take the run past its budget while another goes waits for that one to end,
/// rather than both starting and overshooting by a full wave. With nothing going it starts, so
/// the run never stalls short of its budget.
#[test]
fn trials_at_once_reserve_their_tokens_so_the_budget_is_not_overshot() -> TestResult {
    let fixture = skill()?;
    let setup = fake_harness(fixture.folder.path(), &printing(&[INIT, REPLY, RESULT]))?;
    // Two workers for two cases, each expected (and using) 15 tokens, under a budget of 20.
    let request = EvalRunRequest {
        expected_trial_tokens: Some(15),
        ..quick_check(&fixture, vec![setup], 2)
    };
    let waits = NotedWaits::new(20);
    let (report, noted) = noted_run(&request, &waits);
    assert_eq!(
        noted,
        [
            "started 1 asks",
            "finished asks",
            "started 2 unrelated",
            "finished unrelated",
        ],
        "the second waited for the first rather than start beside it"
    );
    assert!(waits.waited().is_empty(), "nothing going: no pause");
    assert_eq!(report.trials.len(), 2);
    Ok(())
}
