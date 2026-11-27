//! The eval service against a real Library and fake harness scripts: no real harness, network
//! or wall-clock wait. A run that must still be going when the test acts blocks its fake
//! harness on a named pipe the test opens.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;

use domain::eval_run::{EvalRunStatus, EvalTrigger};
use domain::eval_suite::CaseId;
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};
use domain::inputs::CreateResourceInput;
use domain::resource::{InvocationPolicy, ResourceKind};
use engine::commands::{CommandResult, LibraryCommand};
use engine::eval_checks::{CheckResult, EvalRunStart, RunSubject};
use engine::eval_records::EvalRunRecord;
use engine::mutations::{LibraryMutation, MutationOutcome};
use eval_runner::probe::HarnessSetup;
use harnesses::{configuration::HarnessConfiguration, inventory::HarnessEnvironment};
use storage::library_location::resolve_library_location;
use tempfile::TempDir;

use super::*;
use crate::library::LibraryRuntime;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const INIT: &str = r#"{"type":"system","subtype":"init","model":"claude-haiku-4-5"}"#;
const RESULT: &str = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","usage":{"input_tokens":10,"output_tokens":5}}"#;
const LOAD: &str = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Skill","input":{"skill":"kitling:haiku-writer"}}]}}"#;

struct Fixture {
    folder: TempDir,
    runtime: Arc<LibraryRuntime>,
    resource_id: ResourceId,
    /// The first version, without tests.
    first: RevisionId,
    /// The head: the first version plus its tests.
    head: RevisionId,
}

fn execute(runtime: &LibraryRuntime, command: LibraryCommand) -> TestResult<CommandResult> {
    Ok(runtime.execute(command).map_err(|failure| failure.detail)?)
}

fn generation(runtime: &LibraryRuntime) -> TestResult<engine::ids::Generation> {
    Ok(runtime.coordinator().current_generation()?)
}

/// A Library with one skill in two versions: without tests, then with one test.
fn library() -> TestResult<Fixture> {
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
    let first = detail.head_revision_id.clone();
    let CommandResult::Mutation {
        outcome: MutationOutcome::ResourceCommitted {
            head_revision_id, ..
        },
        ..
    } = execute(
        &runtime,
        LibraryCommand::Mutate {
            generation: generation(&runtime)?,
            mutation: LibraryMutation::SaveEvalSuite {
                resource_id: resource_id.clone(),
                files: vec![
                    (
                        "evals/asks/prompt.md".to_owned(),
                        b"Write a haiku about rain.".to_vec(),
                    ),
                    (
                        "evals/asks/graders/loads.md".to_owned(),
                        b"---\ntype: tool_used\ntool: Skill\n---\n".to_vec(),
                    ),
                ],
                expected_head_revision_id: first.clone(),
            },
        },
    )?
    else {
        return Err("the save answered with another result".into());
    };
    Ok(Fixture {
        folder,
        runtime,
        resource_id,
        first,
        head: *head_revision_id,
    })
}

/// A fake `claude` that runs `body`.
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

/// A named pipe: opening it blocks until the other end opens, so a fake harness that writes to
/// it waits until the test reads, without any timer.
fn pipe(folder: &Path) -> TestResult<std::path::PathBuf> {
    let path = folder.join("started");
    let made = std::process::Command::new("mkfifo").arg(&path).status()?;
    if !made.success() {
        return Err("mkfifo failed".into());
    }
    Ok(path)
}

fn start_of(fixture: &Fixture, baseline: Option<RevisionId>) -> EvalRunStart {
    EvalRunStart {
        resource_id: fixture.resource_id.clone(),
        head: fixture.head.clone(),
        baseline,
        harnesses: vec![HarnessId::ClaudeCode, HarnessId::Codex],
        uplift: false,
        trials: 1,
        trigger: EvalTrigger::Manual,
        cases: Vec::new(),
        subject: RunSubject::Head,
    }
}

fn events_until_finished(handle: &EvalRunHandle) -> Vec<EvalRunEvent> {
    let mut events = Vec::new();
    while let Ok(event) = handle.events.recv_blocking() {
        events.push(event);
    }
    events
}

fn recorded(runtime: &LibraryRuntime, resource_id: &ResourceId) -> TestResult<Vec<EvalRunRecord>> {
    let CommandResult::EvalRuns { runs } = execute(
        runtime,
        LibraryCommand::ReadEvalRuns {
            generation: generation(runtime)?,
            resource_id: Some(resource_id.clone()),
            limit: 10,
        },
    )?
    else {
        return Err("the read answered with another result".into());
    };
    Ok(runs)
}

#[test]
fn a_run_reports_each_trial_in_order_then_records_its_check() -> TestResult {
    let fixture = library()?;
    let setup = fake_claude(fixture.folder.path(), &printing(&[INIT, LOAD, RESULT]))?;
    let environment =
        EvalEnvironment::with_harnesses(vec![setup], fixture.folder.path().join("scratch"));
    let plan = plan_library(
        &fixture.runtime,
        &start_of(&fixture, Some(fixture.first.clone())),
        &environment,
    )?;
    // Codex isn't installed here: the plan says so instead of dropping it.
    assert_eq!(
        plan.skipped
            .iter()
            .map(|skipped| skipped.harness)
            .collect::<Vec<_>>(),
        [HarnessId::Codex]
    );
    assert_eq!(plan.first_pass_trials, 2);

    let handle = start(Arc::clone(&fixture.runtime), plan, environment)?;
    let asks = CaseId::try_new("asks")?;
    let trial = |number| EvalRunEvent::TrialStarted {
        number,
        total: 2,
        harness: HarnessId::ClaudeCode,
        case_id: asks.clone(),
    };
    assert_eq!(
        events_until_finished(&handle),
        [
            trial(1),
            trial(2),
            EvalRunEvent::Finished(Ok(EvalRunFinished {
                status: EvalRunStatus::Done,
                trials: 2,
                check: CheckResult::NoRegression,
                subject: RunSubject::Head,
            })),
        ]
    );
    let runs = recorded(&fixture.runtime, &fixture.resource_id)?;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].run_id, handle.run_id);
    assert_eq!(runs[0].status, EvalRunStatus::Done);
    // Storage returns arms in no particular order (by revision digest), so compare as a set.
    assert_eq!(
        runs[0]
            .arms
            .iter()
            .map(|arm| (arm.arm.clone(), arm.trials.len()))
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([
            (Arm::Revision(fixture.first.clone()), 1),
            (Arm::Revision(fixture.head.clone()), 1)
        ])
    );
    assert_eq!(fixture.runtime.scheduler().eval_lane().running(), None);
    // No scratch folder outlives the run.
    assert_eq!(
        fs::read_dir(fixture.folder.path().join("scratch")).map_or(0, Iterator::count),
        0
    );
    Ok(())
}

#[test]
fn one_run_at_a_time_and_cancel_records_what_ran_as_cancelled() -> TestResult {
    let fixture = library()?;
    let started = pipe(fixture.folder.path())?;
    let setup = fake_claude(
        fixture.folder.path(),
        &format!(
            "{}\necho started > '{}'\nsleep 30",
            printing(&[INIT]),
            started.display()
        ),
    )?;
    let environment =
        EvalEnvironment::with_harnesses(vec![setup], fixture.folder.path().join("scratch"));
    let start_run = |environment: &EvalEnvironment| -> Result<EvalRunHandle, EvalError> {
        let plan = plan_library(&fixture.runtime, &start_of(&fixture, None), environment)?;
        start(Arc::clone(&fixture.runtime), plan, environment.clone())
    };
    let first = start_run(&environment)?;
    // Returns once the first trial's harness is running.
    assert_eq!(fs::read_to_string(&started)?, "started\n");

    let second = start_run(&environment);
    assert!(
        matches!(
            &second,
            Err(EvalError::Lane(EvalLaneRefusal::Busy { running })) if running.run_id == first.run_id
        ),
        "{:?}",
        second.as_ref().err()
    );

    assert!(cancel(&fixture.runtime, &first.run_id));
    let events = events_until_finished(&first);
    assert_eq!(
        events.last(),
        Some(&EvalRunEvent::Finished(Ok(EvalRunFinished {
            status: EvalRunStatus::Cancelled,
            trials: 1,
            check: CheckResult::NotCompared,
            subject: RunSubject::Head,
        })))
    );
    let runs = recorded(&fixture.runtime, &fixture.resource_id)?;
    assert_eq!(
        runs.iter()
            .map(|run| (run.run_id.clone(), run.status))
            .collect::<Vec<_>>(),
        [(first.run_id, EvalRunStatus::Cancelled)]
    );
    Ok(())
}

#[test]
fn closing_the_library_cancels_the_run() -> TestResult {
    let fixture = library()?;
    let started = pipe(fixture.folder.path())?;
    let setup = fake_claude(
        fixture.folder.path(),
        &format!("echo started > '{}'\nsleep 30", started.display()),
    )?;
    let environment =
        EvalEnvironment::with_harnesses(vec![setup], fixture.folder.path().join("scratch"));
    let plan = plan_library(&fixture.runtime, &start_of(&fixture, None), &environment)?;
    let handle = start(Arc::clone(&fixture.runtime), plan, environment)?;
    assert_eq!(fs::read_to_string(&started)?, "started\n");
    fixture.runtime.scheduler().close();
    let events = events_until_finished(&handle);
    assert!(
        matches!(
            events.last(),
            Some(EvalRunEvent::Finished(Ok(EvalRunFinished {
                status: EvalRunStatus::Cancelled,
                ..
            })))
        ),
        "{events:?}"
    );
    Ok(())
}

#[test]
fn a_plan_names_why_it_cannot_run() -> TestResult {
    let fixture = library()?;
    let nothing = EvalEnvironment::with_harnesses(Vec::new(), fixture.folder.path().join("s"));
    let no_harness = plan_library(&fixture.runtime, &start_of(&fixture, None), &nothing);
    assert!(
        matches!(&no_harness, Err(EvalError::NoHarness { skipped }) if skipped.len() == 2),
        "{:?}",
        no_harness.as_ref().err()
    );
    let untested = EvalRunStart {
        head: fixture.first.clone(),
        ..start_of(&fixture, None)
    };
    let no_tests = plan_library(&fixture.runtime, &untested, &nothing);
    assert!(
        matches!(no_tests, Err(EvalError::NoTests)),
        "{:?}",
        no_tests.as_ref().err()
    );
    let folder_plan = EvalRunPlan {
        library: None,
        ..plan_library(
            &fixture.runtime,
            &start_of(&fixture, None),
            &EvalEnvironment::with_harnesses(
                vec![fake_claude(fixture.folder.path(), "exit 0")?],
                fixture.folder.path().join("s"),
            ),
        )?
    };
    let refused = start(Arc::clone(&fixture.runtime), folder_plan, nothing);
    assert!(
        matches!(refused, Err(EvalError::NotALibraryRun)),
        "{:?}",
        refused.as_ref().err()
    );
    Ok(())
}

#[test]
fn committed_results_are_read_and_anything_else_is_skipped() {
    let record = format!(
        r#"{{"schema":"kitling.eval-result/1","revisionId":"sha256:{a}","suiteDigest":"sha256:{b}","harness":"claude-code","harnessVersion":"2.1.330","model":"haiku","kitlingVersion":"0.1.0","cases":{{"asks":{{"passes":3,"tries":3,"infrastructure":0}}}},"inputTokens":1,"outputTokens":1,"ranAt":"2026-11-22T00:00:00Z","provenance":{{"kind":"this-mac","path":null}}}}"#,
        a = "a".repeat(64),
        b = "b".repeat(64)
    );
    let array = format!("[{record}]");
    let files: Vec<(String, &[u8])> = vec![
        ("evals/results/one.json".to_owned(), record.as_bytes()),
        ("evals/results/many.json".to_owned(), array.as_bytes()),
        (
            "evals/results/bad.json".to_owned(),
            b"{\"schema\":\"other\"}",
        ),
        ("evals/asks/prompt.md".to_owned(), b"not a result"),
    ];
    let read = committed_results(&files);
    assert_eq!(read.len(), 2);
    assert_eq!(read[0].1.model, "haiku");
}

#[test]
fn the_overview_reads_a_head_once_while_it_stays_the_head() -> TestResult {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let fixture = library()?;
    let overview = read_overview(&fixture.runtime, &BTreeMap::new())?;
    assert_eq!(overview.skills.len(), 1);
    assert_eq!(overview.skills[0].suite_error, None);
    assert_eq!(overview.skills[0].case_count, 1);

    // The head is held: the next overview asks the Library nothing for it.
    let reads = AtomicUsize::new(0);
    let held = fixture.runtime.eval_heads().loaded(&fixture.head, || {
        reads.fetch_add(1, Ordering::SeqCst);
        Err(EvalError::Library("read again".to_owned()))
    });
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    assert!(held.is_ok_and(|head| head.suite.is_some()));
    let again = read_overview(&fixture.runtime, &BTreeMap::new())?;
    assert_eq!(again.skills[0].case_count, 1);

    // A new head is read, and the one it replaced is forgotten.
    let CommandResult::Mutation {
        outcome: MutationOutcome::ResourceCommitted {
            head_revision_id, ..
        },
        ..
    } = execute(
        &fixture.runtime,
        LibraryCommand::Mutate {
            generation: generation(&fixture.runtime)?,
            mutation: LibraryMutation::SaveEvalSuite {
                resource_id: fixture.resource_id.clone(),
                files: vec![
                    (
                        "evals/asks/prompt.md".to_owned(),
                        b"Write a haiku.".to_vec(),
                    ),
                    (
                        "evals/asks/graders/loads.md".to_owned(),
                        b"---\ntype: tool_used\ntool: Skill\n---\n".to_vec(),
                    ),
                    (
                        "evals/rhymes/prompt.md".to_owned(),
                        b"Write a rhyme.".to_vec(),
                    ),
                    (
                        "evals/rhymes/graders/loads.md".to_owned(),
                        b"---\ntype: tool_used\ntool: Skill\n---\n".to_vec(),
                    ),
                ],
                expected_head_revision_id: fixture.head.clone(),
            },
        },
    )?
    else {
        return Err("the save answered with another result".into());
    };
    let moved = read_overview(&fixture.runtime, &BTreeMap::new())?;
    assert_eq!(moved.skills[0].case_count, 2);
    assert_eq!(
        fixture
            .runtime
            .eval_heads()
            .heads()
            .keys()
            .collect::<Vec<_>>(),
        [&*head_revision_id]
    );
    Ok(())
}

#[test]
fn a_head_the_library_could_not_read_is_read_again() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let cache = HeadCache::default();
    let reads = AtomicUsize::new(0);
    let revision = RevisionId::try_new(format!("sha256:{}", "a".repeat(64)))
        .unwrap_or_else(|error| panic!("{error:?}: valid"));
    for _ in 0..2 {
        let loaded = cache.loaded(&revision, || {
            reads.fetch_add(1, Ordering::SeqCst);
            Err(EvalError::Library("the Library is busy".to_owned()))
        });
        assert_eq!(
            loaded.err().map(|error| error.detail).as_deref(),
            Some("the Library is busy")
        );
    }
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

#[test]
fn out_of_bounds_eval_commands_fail_as_invalid_with_their_reason() -> TestResult {
    use engine::errors::FailureClass;
    let fixture = library()?;
    let refused = |command| match fixture.runtime.execute(command) {
        Err(failure) => Ok((failure.class, failure.detail)),
        Ok(_) => Err("the command was refused"),
    };
    assert_eq!(
        refused(LibraryCommand::ReadEvalRuns {
            generation: generation(&fixture.runtime)?,
            resource_id: None,
            limit: 0,
        })?,
        (
            FailureClass::Invalid,
            "an eval read takes 1 to 200 runs, not 0".to_owned()
        )
    );
    assert_eq!(
        refused(LibraryCommand::RecordEvalRun {
            generation: generation(&fixture.runtime)?,
            record: Box::new(EvalRunRecord {
                run_id: domain::eval_run::EvalRunId::try_new("backwards")?,
                resource_id: fixture.resource_id.clone(),
                started_at_ms: 10,
                finished_at_ms: 5,
                trigger: EvalTrigger::Manual,
                started_by: None,
                status: EvalRunStatus::Done,
                arms: Vec::new(),
            }),
        })?,
        (
            FailureClass::Invalid,
            "the run's times are out of order".to_owned()
        )
    );
    Ok(())
}

/// An unreadable head says what is wrong in a plain sentence; the reader's own text is kept
/// for the Details disclosure.
#[test]
fn an_unreadable_head_reads_as_a_plain_sentence() {
    let error = suite_error(&EvalError::Skill(SkillLoadError::NoEntrypoint));
    assert_eq!(
        error.message,
        "The skill has no SKILL.md, or SKILL.md isn't text."
    );
    assert_eq!(error.detail, SkillLoadError::NoEntrypoint.to_string());

    let library = suite_error(&EvalError::Library("database is locked".to_owned()));
    assert_eq!(
        library.message,
        "Kitling couldn't read this version from your Library."
    );
    assert_eq!(library.detail, "database is locked");
}
