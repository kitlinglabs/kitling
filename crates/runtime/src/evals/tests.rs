//! The eval service against a real Library and fake harness scripts: no real harness, network
//! or wall-clock wait. A run that must still be going when the test acts blocks its fake
//! harness on a named pipe the test opens.

use std::collections::{BTreeMap, BTreeSet};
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
    start_on(fixture, &fixture.head, baseline)
}

fn start_on(fixture: &Fixture, head: &RevisionId, baseline: Option<RevisionId>) -> EvalRunStart {
    EvalRunStart {
        resource_id: fixture.resource_id.clone(),
        head: head.clone(),
        baseline,
        harnesses: vec![HarnessId::ClaudeCode, HarnessId::Codex],
        uplift: false,
        depth: engine::eval_run::RunDepth::QuickCheck,
        trigger: EvalTrigger::Manual,
        cases: Vec::new(),
        subject: RunSubject::Head,
        cells: engine::eval_run::RunCells::All,
        models: domain::eval_suite::ModelPins::default(),
        stored: engine::eval_checks::StoredResults::Reuse,
    }
}

/// Saves `content` as the skill's SKILL.md, its tests kept: a version that delivers other
/// files. Returns the new head.
fn edit_skill(fixture: &Fixture, content: &str) -> TestResult<RevisionId> {
    let CommandResult::Resource { detail } = execute(
        &fixture.runtime,
        LibraryCommand::ReadResource {
            generation: generation(&fixture.runtime)?,
            resource_id: fixture.resource_id.clone(),
        },
    )?
    else {
        return Err("the read answered with another result".into());
    };
    let CommandResult::Mutation {
        outcome: MutationOutcome::ResourceCommitted {
            head_revision_id, ..
        },
        ..
    } = execute(
        &fixture.runtime,
        LibraryCommand::Mutate {
            generation: generation(&fixture.runtime)?,
            mutation: LibraryMutation::UpdateResource {
                input: domain::inputs::UpdateResourceInput {
                    id: fixture.resource_id.clone(),
                    name: detail.resource.name.clone(),
                    description: detail.resource.description.clone(),
                    content: content.to_owned(),
                    tags: detail.resource.tags.clone(),
                    invocation_policy: detail.resource.invocation_policy,
                },
                precondition: detail.precondition(),
            },
        },
    )?
    else {
        return Err("the edit answered with another result".into());
    };
    Ok(*head_revision_id)
}

fn effort(value: &str) -> EvalEffort {
    EvalEffort::new(value).unwrap_or_else(|error| panic!("{value}: {error:?}"))
}

fn model(value: &str) -> EvalModel {
    EvalModel::new(value).unwrap_or_else(|error| panic!("{error}"))
}

/// Evals set up in Claude Code on sonnet, drafted and judged on opus.
fn eval_setup() -> EvalSetup {
    EvalSetup::new(
        BTreeMap::from([(HarnessId::ClaudeCode, model("sonnet"))]),
        model("opus"),
    )
    .unwrap_or_else(|error| panic!("{error}"))
}

/// A trial runs on the eval's own model for its harness, else the setup's; the judge and
/// drafting run on the setup's drafting model, never the trials' or the eval's.
#[test]
fn models_come_from_the_eval_then_the_setup_and_the_judge_from_the_setup() -> TestResult {
    let folder = TempDir::new()?;
    let files: Vec<(&str, &[u8])> = vec![
        (
            "evals/config.toml",
            b"[models]\ncodex = \"o3\"\nclaude-code = \"haiku\"\n",
        ),
        ("evals/writes/prompt.md", b"Write haiku.md"),
        (
            "evals/writes/graders/judge.md",
            b"---\ntype: llm\ncriteria: It is a haiku.\n---\n",
        ),
    ];
    let views: Vec<domain::eval_suite_reader::SuiteFile<'_>> = files
        .iter()
        .map(|(path, content)| domain::eval_suite_reader::SuiteFile {
            relative_path: path,
            content,
        })
        .collect();
    let pinned = domain::eval_suite_reader::read_suite(&views)?.ok_or("a suite")?;
    let fallback = BTreeMap::from([
        (HarnessId::ClaudeCode, model("sonnet")),
        (HarnessId::Pi, model("gpt-5.5")),
    ]);
    assert_eq!(
        run_models(
            pinned.pins(),
            &[HarnessId::ClaudeCode, HarnessId::Pi, HarnessId::Cursor],
            &fallback,
            &BTreeMap::from([(HarnessId::Pi, effort("high"))]),
        ),
        BTreeMap::from([
            (
                HarnessId::ClaudeCode,
                ModelChoice {
                    model: Some("haiku".to_owned()),
                    effort: None,
                },
            ),
            (
                HarnessId::Pi,
                ModelChoice {
                    model: Some("gpt-5.5".to_owned()),
                    effort: Some(effort("high")),
                },
            ),
        ]),
        "the eval's own model wins; a harness with neither runs on its default"
    );
    let claude = fake_claude(folder.path(), "exit 0")?;
    let environment = EvalEnvironment::with_harnesses(vec![claude], folder.path().join("s"));
    let judge = judge(&pinned, &model("opus"), &environment, &environment.lookup())
        .ok_or("a model-judged case gets a judge")?;
    assert_eq!(judge.model, "opus", "not the eval's Claude Code model");
    Ok(())
}

/// Drafting asks Claude Code on the model it is given: Set up evals' drafting model.
#[test]
fn drafting_runs_on_the_given_model() -> TestResult {
    let folder = TempDir::new()?;
    let answer = r#"{"type":"result","structured_output":{"should":["Write a haiku."],"should_not":[],"tasks":[]}}"#;
    let claude = fake_claude(
        folder.path(),
        &format!("case \"$*\" in *'--model opus'*) printf '%s\\n' '{answer}';; esac"),
    )?;
    let environment = EvalEnvironment::with_harnesses(vec![claude], folder.path().join("s"));
    let cancel = AtomicBool::new(false);
    let source = domain::eval_drafting::DraftSource {
        name: "Haiku".to_owned(),
        slug: "haiku".to_owned(),
        description: "Haiku.".to_owned(),
        body: "Count syllables.".to_owned(),
        invocation: domain::eval_drafting::SkillInvocation::ModelOrUser,
    };
    let drafted = draft_cases(&environment, &model("opus"), &source, &cancel)?;
    assert_eq!(
        drafted
            .iter()
            .map(|case| case.prompt.as_str())
            .collect::<Vec<_>>(),
        ["Write a haiku."]
    );
    assert!(
        draft_cases(&environment, &model("haiku"), &source, &cancel).is_err(),
        "the stand-in answers only on opus"
    );
    Ok(())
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

/// What a recorded run took, as its finish says: start to end, and every trial's tokens.
fn took_of(run: &EvalRunRecord) -> RunTook {
    RunTook {
        duration_ms: u64::try_from(run.finished_at_ms - run.started_at_ms).unwrap_or(0),
        tokens: run
            .arms
            .iter()
            .map(|arm| {
                let (input, output) = arm.tokens();
                input + output
            })
            .sum(),
    }
}

#[test]
fn a_run_reports_each_trial_in_order_then_records_its_check() -> TestResult {
    let fixture = library()?;
    // A version that delivers other files than the one before: both run, and are compared.
    let edited = edit_skill(&fixture, "# Haiku\n\nCount the syllables.\n")?;
    let setup = fake_claude(fixture.folder.path(), &printing(&[INIT, LOAD, RESULT]))?;
    let environment =
        EvalEnvironment::with_harnesses(vec![setup], fixture.folder.path().join("scratch"));
    let plan = plan_library(
        &fixture.runtime,
        &start_on(&fixture, &edited, Some(fixture.head.clone())),
        &eval_setup(),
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
    assert_eq!(plan.work.trials(), 2);
    let planned_groups = plan.work.groups.clone();

    let handle = start(
        Arc::clone(&fixture.runtime),
        plan,
        environment,
        WhenBusy::Refuse,
    )?;
    let asks = CaseId::try_new("asks")?;
    let trial = |number| EvalRunEvent::TrialStarted {
        number,
        total: 2,
        harness: HarnessId::ClaudeCode,
        case_id: asks.clone(),
    };
    let events = events_until_finished(&handle);
    let runs = recorded(&fixture.runtime, &fixture.resource_id)?;
    assert_eq!(runs.len(), 1, "{runs:?}");
    let started: Vec<&EvalRunEvent> = events
        .iter()
        .filter(|event| !matches!(event, EvalRunEvent::TrialFinished(_)))
        .collect();
    assert_eq!(
        started,
        [
            &EvalRunEvent::Begun {
                started_at_ms: runs[0].started_at_ms
            },
            &EvalRunEvent::Planned(PlannedPass {
                pass: engine::eval_run::RunPass::First,
                cases: 1,
                work: engine::eval_estimate::PlannedWork {
                    groups: planned_groups,
                    confirm_up_to: 0,
                },
            }),
            &trial(1),
            &trial(2),
            &EvalRunEvent::Finished(Ok(EvalRunFinished {
                status: EvalRunStatus::Done,
                trials: 2,
                check: CheckResult::NoRegression,
                subject: RunSubject::Head,
                took: took_of(&runs[0]),
            })),
        ]
    );
    // Each trial is reported once stored, right after it started, in order.
    let EvalRunEvent::TrialFinished(stored) = &events[3] else {
        return Err(format!("{:?}", events[3]).into());
    };
    // A trigger trial stops once the skill loads, before the harness reports usage (S5).
    assert_eq!(
        (
            &stored.case_id,
            stored.trial_no,
            stored.harness,
            stored.kind,
            stored.tokens
        ),
        (&asks, 1, HarnessId::ClaudeCode, TrialKind::ShouldLoad, None)
    );
    assert!(!stored.steps.is_empty(), "See trial shows what it did");
    assert!(matches!(&events[5], EvalRunEvent::TrialFinished(_)));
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
            (Arm::Revision(fixture.head.clone()), 1),
            (Arm::Revision(edited), 1)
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

/// A queued run waits for the run holding the lane, then starts; a usage limit pauses it (on the
/// lane too) until the reset the harness gave, on the environment's clock, and the refused trial
/// runs again: nothing of it is recorded.
#[test]
fn a_queued_run_starts_after_the_lane_frees_and_pauses_on_a_usage_limit() -> TestResult {
    use std::sync::atomic::{AtomicI64, Ordering};
    let fixture = library()?;
    let calls = fixture.folder.path().join("calls");
    let limited = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1800000600}}"#;
    let refused = r#"{"type":"result","subtype":"success","is_error":true,"result":"You have hit your 5-hour limit"}"#;
    let body = format!(
        "n=$(( $(cat '{calls}' 2>/dev/null || echo 0) + 1 ))\necho $n > '{calls}'\nif [ $n -eq 1 ]; then\n{}\nexit 1\nfi\n{}",
        printing(&[INIT, limited, refused]),
        printing(&[INIT, LOAD, RESULT]),
        calls = calls.display(),
    );
    let setup = fake_claude(fixture.folder.path(), &body)?;
    let clock = Arc::new(AtomicI64::new(1_800_000_000_000));
    let (now, slept) = (Arc::clone(&clock), Arc::clone(&clock));
    let environment =
        EvalEnvironment::with_harnesses(vec![setup], fixture.folder.path().join("scratch"))
            .with_wait_seams(waits::WaitSeams::new(
                move || now.load(Ordering::Relaxed),
                move |duration| {
                    slept.fetch_add(
                        i64::try_from(duration.as_millis()).unwrap_or(i64::MAX),
                        Ordering::Relaxed,
                    );
                },
                |_| eval_runner::probe::SignIn::SignedIn,
            ));
    let plan = plan_library(
        &fixture.runtime,
        &start_on(&fixture, &fixture.head, None),
        &eval_setup(),
        &environment,
    )?;
    let lane = fixture.runtime.scheduler().eval_lane().clone();
    let holding = lane
        .admit(
            EvalRunId::try_new("holding")?,
            RunLabel {
                skill: "api-design".to_owned(),
                ..RunLabel::default()
            },
        )
        .map_err(|error| error.to_string())?;
    let handle = start(
        Arc::clone(&fixture.runtime),
        plan,
        environment,
        WhenBusy::Queue,
    )?;
    assert_eq!(
        lane.queued()
            .iter()
            .map(|queued| queued.run_id.clone())
            .collect::<Vec<_>>(),
        std::slice::from_ref(&handle.run_id)
    );
    assert!(
        handle.events.try_recv().is_err(),
        "nothing starts while it waits"
    );
    drop(holding);
    let events = events_until_finished(&handle);
    let pause = RunPause::UsageLimit {
        harness: HarnessId::ClaudeCode,
        resumes_at_ms: 1_800_000_600_000,
    };
    let said: Vec<&EvalRunEvent> = events
        .iter()
        .filter(|event| {
            matches!(
                event,
                EvalRunEvent::Paused { .. } | EvalRunEvent::Resumed { .. }
            )
        })
        .collect();
    // The pause is stamped when the run's thread passes it on: the fake sleep moves the clock
    // at once (under load, before the stamp), so only its bounds are fixed, the reset
    // included; the resume is stamped at the reset.
    let [
        EvalRunEvent::Paused {
            pause: paused,
            at_ms: paused_at,
        },
        EvalRunEvent::Resumed { at_ms: resumed_at },
    ] = said.as_slice()
    else {
        return Err(format!("one pause and its resume: {said:?}").into());
    };
    assert_eq!(paused, &pause);
    assert!(
        (1_800_000_000_000..=1_800_000_600_000).contains(paused_at),
        "{paused_at}"
    );
    assert_eq!(*resumed_at, 1_800_000_600_000);
    assert_eq!(clock.load(Ordering::Relaxed), 1_800_000_600_000);
    let Some(EvalRunEvent::Finished(Ok(finished))) = events.last() else {
        return Err(format!("the run finished: {events:?}").into());
    };
    assert_eq!((finished.status, finished.trials), (EvalRunStatus::Done, 1));
    let runs = recorded(&fixture.runtime, &fixture.resource_id)?;
    let trials: usize = runs[0].arms.iter().map(|arm| arm.trials.len()).sum();
    assert_eq!(trials, 1, "the refused trial isn't recorded");
    assert_eq!(lane.current(), None);
    Ok(())
}

/// Both harnesses run at once, each with Set up evals' two trials at once: four trials that end
/// only once all four run together all end, each is recorded once, and the run counts them once.
#[test]
fn a_run_goes_side_by_side_records_every_trial_and_counts_once() -> TestResult {
    let fixture = library()?;
    let edited = edit_skill(&fixture, "# Haiku\n\nCount the syllables.\n")?;
    let meeting = fixture.folder.path().join("meeting");
    fs::create_dir_all(&meeting)?;
    let body = format!(
        "touch '{meeting}/arrived.'$$\ni=0\nwhile [ \"$(ls '{meeting}' | wc -l)\" -lt 4 ] && [ $i -lt 2000 ]; do sleep 0.01; i=$((i+1)); done\n{}",
        printing(&[INIT, LOAD, RESULT]),
        meeting = meeting.display(),
    );
    let codex_folder = fixture.folder.path().join("codex");
    fs::create_dir_all(&codex_folder)?;
    let setups = vec![
        fake_claude(fixture.folder.path(), &body)?,
        HarnessSetup {
            harness: HarnessId::Codex,
            ..fake_claude(&codex_folder, &body)?
        },
    ];
    let environment =
        EvalEnvironment::with_harnesses(setups, fixture.folder.path().join("scratch"));
    let setup = EvalSetup::new(
        BTreeMap::from([
            (HarnessId::ClaudeCode, model("sonnet")),
            (HarnessId::Codex, model("o3")),
        ]),
        model("opus"),
    )?
    .with_trials_at_once(
        crate::preferences::eval_setup::TrialsAtOnce::new(2).ok_or("2 is in range")?,
    );
    let plan = plan_library(
        &fixture.runtime,
        &start_on(&fixture, &edited, Some(fixture.head.clone())),
        &setup,
        &environment,
    )?;
    assert_eq!(plan.work.trials(), 4);
    let handle = start(
        Arc::clone(&fixture.runtime),
        plan,
        environment,
        WhenBusy::Refuse,
    )?;
    let events = events_until_finished(&handle);
    let started: Vec<(usize, usize)> = events
        .iter()
        .filter_map(|event| match event {
            EvalRunEvent::TrialStarted { number, total, .. } => Some((*number, *total)),
            _ => None,
        })
        .collect();
    assert_eq!(started, [(1, 4), (2, 4), (3, 4), (4, 4)]);
    let finished: Vec<&FinishedTrial> = events
        .iter()
        .filter_map(|event| match event {
            EvalRunEvent::TrialFinished(trial) => Some(trial),
            _ => None,
        })
        .collect();
    assert_eq!(finished.len(), 4);
    assert!(
        finished
            .iter()
            .all(|trial| trial.outcome == TrialOutcome::Pass),
        "every trial met the others: {finished:?}"
    );
    let runs = recorded(&fixture.runtime, &fixture.resource_id)?;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].status, EvalRunStatus::Done);
    let mut cells: Vec<(HarnessId, usize)> = runs[0]
        .arms
        .iter()
        .map(|arm| (arm.harness, arm.trials.len()))
        .collect();
    cells.sort_unstable();
    assert_eq!(
        cells,
        [
            (HarnessId::ClaudeCode, 1),
            (HarnessId::ClaudeCode, 1),
            (HarnessId::Codex, 1),
            (HarnessId::Codex, 1)
        ]
    );
    Ok(())
}

/// The desktop's estimate counts a run from the overview card, without probing: the same
/// trials, judge calls and confirm bound per harness and model as the plan runs.
#[test]
fn the_desktop_counts_what_the_plan_runs() -> TestResult {
    let fixture = library()?;
    let setup = fake_claude(fixture.folder.path(), &printing(&[INIT, LOAD, RESULT]))?;
    let environment =
        EvalEnvironment::with_harnesses(vec![setup], fixture.folder.path().join("scratch"));
    let overview = read_overview(
        &fixture.runtime,
        &BTreeMap::new(),
        &RunContext::default(),
        0,
    )?;
    let card = &overview.skills[0];
    let start = engine::eval_checks::manual_run(
        card,
        &[HarnessId::ClaudeCode],
        engine::eval_run::RunDepth::Standard,
    )
    .ok_or("the skill has a head")?;
    let plan = plan_library(&fixture.runtime, &start, &eval_setup(), &environment)?;
    let models = chosen_models(&run_models(
        &card.models,
        &start.harnesses,
        eval_setup().models(),
        eval_setup().efforts(),
    ));
    assert_eq!(
        engine::eval_estimate::PlannedWork::of_start(&start, &card.cases, &models),
        plan.work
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
        let plan = plan_library(
            &fixture.runtime,
            &start_of(&fixture, None),
            &eval_setup(),
            environment,
        )?;
        start(
            Arc::clone(&fixture.runtime),
            plan,
            environment.clone(),
            WhenBusy::Refuse,
        )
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
    let runs = recorded(&fixture.runtime, &fixture.resource_id)?;
    assert_eq!(
        runs.iter()
            .map(|run| (run.run_id.clone(), run.status))
            .collect::<Vec<_>>(),
        [(first.run_id, EvalRunStatus::Cancelled)]
    );
    assert_eq!(
        runs[0]
            .arms
            .iter()
            .map(|arm| arm.trials.len())
            .sum::<usize>(),
        1,
        "exactly the trials that ended are stored"
    );
    assert_eq!(
        events.last(),
        Some(&EvalRunEvent::Finished(Ok(EvalRunFinished {
            status: EvalRunStatus::Cancelled,
            trials: 1,
            check: CheckResult::NotCompared,
            subject: RunSubject::Head,
            took: took_of(&runs[0]),
        })))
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
    let plan = plan_library(
        &fixture.runtime,
        &start_of(&fixture, None),
        &eval_setup(),
        &environment,
    )?;
    let handle = start(
        Arc::clone(&fixture.runtime),
        plan,
        environment,
        WhenBusy::Refuse,
    )?;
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
    let no_harness = plan_library(
        &fixture.runtime,
        &start_of(&fixture, None),
        &eval_setup(),
        &nothing,
    );
    assert!(
        matches!(&no_harness, Err(EvalError::NoHarness { skipped }) if skipped.len() == 2),
        "{:?}",
        no_harness.as_ref().err()
    );
    let untested = EvalRunStart {
        head: fixture.first.clone(),
        ..start_of(&fixture, None)
    };
    let no_tests = plan_library(&fixture.runtime, &untested, &eval_setup(), &nothing);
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
            &eval_setup(),
            &EvalEnvironment::with_harnesses(
                vec![fake_claude(fixture.folder.path(), "exit 0")?],
                fixture.folder.path().join("s"),
            ),
        )?
    };
    let refused = start(
        Arc::clone(&fixture.runtime),
        folder_plan,
        nothing,
        WhenBusy::Refuse,
    );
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
    let overview = read_overview(
        &fixture.runtime,
        &BTreeMap::new(),
        &RunContext::default(),
        0,
    )?;
    assert_eq!(overview.skills.len(), 1);
    assert_eq!(overview.skills[0].suite_error, None);
    assert_eq!(overview.skills[0].cases.len(), 1);

    // The head is held: the next overview asks the Library nothing for it.
    let reads = AtomicUsize::new(0);
    let held = fixture.runtime.eval_heads().loaded(&fixture.head, || {
        reads.fetch_add(1, Ordering::SeqCst);
        Err(EvalError::Library("read again".to_owned()))
    });
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    assert!(held.is_ok_and(|head| head.suite.is_some()));
    let again = read_overview(
        &fixture.runtime,
        &BTreeMap::new(),
        &RunContext::default(),
        0,
    )?;
    assert_eq!(again.skills[0].cases.len(), 1);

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
    let moved = read_overview(
        &fixture.runtime,
        &BTreeMap::new(),
        &RunContext::default(),
        0,
    )?;
    assert_eq!(moved.skills[0].cases.len(), 2);
    // The new head and its baseline (the head it replaced) are held; the first version, no
    // longer either, is forgotten.
    assert_eq!(
        fixture
            .runtime
            .eval_heads()
            .heads()
            .keys()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([&*head_revision_id, &fixture.head])
    );
    Ok(())
}

/// A skill with no eval has its head read too, so the picker knows which Quality checks it
/// fails; the Library's loads come with the overview (none recorded here).
#[test]
fn the_overview_reads_an_untested_skills_quality() -> TestResult {
    let fixture = library()?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::Resource { resource_id },
        ..
    } = execute(
        &fixture.runtime,
        LibraryCommand::Mutate {
            generation: generation(&fixture.runtime)?,
            mutation: LibraryMutation::CreateResource {
                input: CreateResourceInput {
                    name: "limerick-writer".to_owned(),
                    description: "Writes limericks.".to_owned(),
                    kind: ResourceKind::Skill,
                    content: "# Limericks\n".to_owned(),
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
    let overview = read_overview(
        &fixture.runtime,
        &BTreeMap::new(),
        &RunContext::default(),
        0,
    )?;
    let untested = overview
        .untested
        .iter()
        .find(|skill| skill.resource_id == resource_id)
        .ok_or("the new skill has no eval")?;
    let says_when = untested
        .quality
        .iter()
        .find(|result| result.check == engine::eval_scoring::QualityCheck::SaysWhen)
        .ok_or("its Quality checks were read")?;
    assert!(!says_when.passed, "its description doesn't say when");
    assert_eq!(overview.loads, BTreeMap::new());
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
        refused(LibraryCommand::FinishEvalRun {
            generation: generation(&fixture.runtime)?,
            end: engine::eval_records::EvalRunEnd {
                run_id: domain::eval_run::EvalRunId::try_new("still")?,
                finished_at_ms: 5,
                status: EvalRunStatus::Interrupted,
            },
        })?,
        (
            FailureClass::Invalid,
            "a run doesn't end as interrupted".to_owned()
        )
    );
    Ok(())
}

/// A run the app was running when it quit reads as interrupted the next time the overview is
/// read, its finished trials counting and the rest missing for Finish run.
#[test]
fn a_run_left_running_reads_as_interrupted_with_its_trials() -> TestResult {
    let fixture = library()?;
    let setup = fake_claude(fixture.folder.path(), &printing(&[INIT, LOAD, RESULT]))?;
    let environment =
        EvalEnvironment::with_harnesses(vec![setup], fixture.folder.path().join("scratch"));
    let start = EvalRunStart {
        depth: engine::eval_run::RunDepth::Trials(std::num::NonZeroU32::MIN.saturating_add(1)),
        ..start_of(&fixture, None)
    };
    let plan = plan_library(&fixture.runtime, &start, &eval_setup(), &environment)?;
    let planned = plan.planned_cells();
    assert_eq!(planned.len(), 2);
    // What a quit leaves: the run begun, one trial stored, no end.
    let run_id = domain::eval_run::EvalRunId::try_new("quit")?;
    execute(
        &fixture.runtime,
        LibraryCommand::BeginEvalRun {
            generation: generation(&fixture.runtime)?,
            begin: Box::new(EvalRunBegin {
                run_id: run_id.clone(),
                resource_id: fixture.resource_id.clone(),
                started_at_ms: 1_000,
                trigger: EvalTrigger::Manual,
                started_by: None,
                planned: planned.clone(),
                reused: Vec::new(),
            }),
        },
    )?;
    let suite_digest = plan.request.suite.digest().clone();
    let case = plan.request.suite.cases()[0].clone();
    execute(
        &fixture.runtime,
        LibraryCommand::RecordEvalTrial {
            generation: generation(&fixture.runtime)?,
            trial: Box::new(EvalTrialWrite {
                run_id,
                ended_at_ms: 1_010,
                arm: EvalArmKey {
                    asked_effort: None,
                    arm: Arm::Revision(fixture.head.clone()),
                    harness: HarnessId::ClaudeCode,
                    model: "claude-sonnet-4-5".to_owned(),
                    asked_model: Some("sonnet".to_owned()),
                    harness_version: "2.1.330".to_owned(),
                    suite_digest,
                    delivered_digest: plan.request.arms[0].delivered_digest(),
                },
                trial: EvalTrialRecord {
                    effort: None,
                    case_id: case.id.clone(),
                    kind: TrialKind::of(&case),
                    trial_no: 1,
                    outcome: TrialOutcome::Pass,
                    metrics: domain::eval_result::TrialMetrics::default(),
                    transcript: Transcript::NotKept,
                    steps: Vec::new(),
                    case_digest: case.digest(),
                    model: Some("claude-sonnet-4-5".to_owned()),
                    judge_model: None,
                },
            }),
        },
    )?;
    let overview = read_overview(
        &fixture.runtime,
        &BTreeMap::new(),
        &RunContext::default(),
        0,
    )?;
    let latest = overview.skills[0]
        .latest_run
        .clone()
        .ok_or("the head has a latest run")?;
    assert_eq!(
        (latest.status, latest.finished, latest.planned),
        (EvalRunStatus::Interrupted, 1, 2)
    );
    assert_eq!(latest.missing, planned[1..].to_vec());
    assert!(overview.skills[0].head_tested, "its trial counts");
    let runs = recorded(&fixture.runtime, &fixture.resource_id)?;
    assert_eq!(runs[0].status, EvalRunStatus::Interrupted, "stored as such");
    Ok(())
}

/// `case`'s trial `trial_no` of `plan`'s first arm, passing, as a run records it.
fn passing_trial(
    plan: &EvalRunPlan,
    fixture: &Fixture,
    run_id: &EvalRunId,
    trial_no: u32,
) -> Box<EvalTrialWrite> {
    let case = plan.request.suite.cases()[0].clone();
    Box::new(EvalTrialWrite {
        run_id: run_id.clone(),
        ended_at_ms: 1_000 + i64::from(trial_no),
        arm: EvalArmKey {
            asked_effort: None,
            arm: Arm::Revision(fixture.head.clone()),
            harness: HarnessId::ClaudeCode,
            model: "claude-sonnet-4-5".to_owned(),
            asked_model: Some("sonnet".to_owned()),
            harness_version: "2.1.330".to_owned(),
            suite_digest: plan.request.suite.digest().clone(),
            delivered_digest: plan.request.arms[0].delivered_digest(),
        },
        trial: EvalTrialRecord {
            effort: None,
            case_id: case.id.clone(),
            kind: TrialKind::of(&case),
            trial_no,
            outcome: TrialOutcome::Pass,
            metrics: domain::eval_result::TrialMetrics::default(),
            transcript: Transcript::NotKept,
            steps: Vec::new(),
            case_digest: case.digest(),
            model: Some("claude-sonnet-4-5".to_owned()),
            judge_model: None,
        },
    })
}

/// A before-update check that lets its update apply records the update's own cases on the same
/// admission, under an id of their own. Opening Evals between two of those trials reads the
/// overview, which must not take the own-cases run for one a quit left behind: its next trial
/// still records, and it stays running.
#[test]
fn the_overview_leaves_an_updates_own_cases_running_between_trials() -> TestResult {
    let fixture = library()?;
    let setup = fake_claude(fixture.folder.path(), &printing(&[INIT, LOAD, RESULT]))?;
    let environment =
        EvalEnvironment::with_harnesses(vec![setup], fixture.folder.path().join("scratch"));
    let start = EvalRunStart {
        depth: engine::eval_run::RunDepth::Trials(std::num::NonZeroU32::MIN.saturating_add(1)),
        ..start_of(&fixture, None)
    };
    let plan = plan_library(&fixture.runtime, &start, &eval_setup(), &environment)?;
    // The lane holds the check's admission; the own cases record under another id.
    let lane = fixture.runtime.scheduler().eval_lane().clone();
    let admission = lane.admit(EvalRunId::try_new("check")?, RunLabel::default())?;
    let own_cases = EvalRunId::try_new("own-cases")?;
    admission.recording(&own_cases);
    execute(
        &fixture.runtime,
        LibraryCommand::BeginEvalRun {
            generation: generation(&fixture.runtime)?,
            begin: Box::new(EvalRunBegin {
                run_id: own_cases.clone(),
                resource_id: fixture.resource_id.clone(),
                started_at_ms: 1_000,
                trigger: EvalTrigger::BeforeUpdate,
                started_by: None,
                planned: plan.planned_cells(),
                reused: Vec::new(),
            }),
        },
    )?;
    execute(
        &fixture.runtime,
        LibraryCommand::RecordEvalTrial {
            generation: generation(&fixture.runtime)?,
            trial: passing_trial(&plan, &fixture, &own_cases, 1),
        },
    )?;
    let overview = read_overview(
        &fixture.runtime,
        &BTreeMap::new(),
        &RunContext::default(),
        0,
    )?;
    let latest = overview.skills[0]
        .latest_run
        .clone()
        .ok_or("the head has a latest run")?;
    assert_eq!(latest.status, EvalRunStatus::Running);
    execute(
        &fixture.runtime,
        LibraryCommand::RecordEvalTrial {
            generation: generation(&fixture.runtime)?,
            trial: passing_trial(&plan, &fixture, &own_cases, 2),
        },
    )?;
    let runs = recorded(&fixture.runtime, &fixture.resource_id)?;
    assert_eq!(runs[0].status, EvalRunStatus::Running, "never interrupted");
    // Once the admission ends, a run still recorded running is one a quit left behind.
    drop(admission);
    read_overview(
        &fixture.runtime,
        &BTreeMap::new(),
        &RunContext::default(),
        0,
    )?;
    let runs = recorded(&fixture.runtime, &fixture.resource_id)?;
    assert_eq!(runs[0].status, EvalRunStatus::Interrupted);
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

/// Saves `files` as the skill's `evals/` on top of its head (an eval-only save); returns the
/// new head.
fn save_suite(fixture: &Fixture, files: &[(&str, &str)]) -> TestResult<RevisionId> {
    let CommandResult::Resource { detail } = execute(
        &fixture.runtime,
        LibraryCommand::ReadResource {
            generation: generation(&fixture.runtime)?,
            resource_id: fixture.resource_id.clone(),
        },
    )?
    else {
        return Err("the read answered with another result".into());
    };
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
                files: files
                    .iter()
                    .map(|(path, content)| ((*path).to_owned(), content.as_bytes().to_vec()))
                    .collect(),
                expected_head_revision_id: detail.head_revision_id.clone(),
            },
        },
    )?
    else {
        return Err("the save answered with another result".into());
    };
    Ok(*head_revision_id)
}

/// "asks" (should load) and the task "writes" with `writes` as its prompt, passing when the
/// reply says "ok".
fn two_cases(writes: &str) -> [(&'static str, &str); 4] {
    [
        ("evals/asks/prompt.md", "Write a haiku about rain."),
        (
            "evals/asks/graders/loads.md",
            "---\ntype: tool_used\ntool: Skill\n---\n",
        ),
        ("evals/writes/prompt.md", writes),
        (
            "evals/writes/graders/replies.md",
            "---\ntype: regex\npattern: ok\n---\n",
        ),
    ]
}

/// The (arm, case) of each trial `plan` runs, in order.
fn cells_of(plan: &EvalRunPlan) -> Vec<(Arm, String)> {
    plan.planned_cells()
        .into_iter()
        .map(|cell| (cell.arm, cell.case_id.as_str().to_owned()))
        .collect()
}

/// Starts `plan` and waits for its end.
fn run_to_end(
    fixture: &Fixture,
    plan: EvalRunPlan,
    environment: &EvalEnvironment,
) -> TestResult<EvalRunFinished> {
    let handle = start(
        Arc::clone(&fixture.runtime),
        plan,
        environment.clone(),
        WhenBusy::Refuse,
    )?;
    match events_until_finished(&handle).pop() {
        Some(EvalRunEvent::Finished(Ok(finished))) => Ok(finished),
        other => Err(format!("{other:?}").into()),
    }
}

/// A run context on the test setup with Claude Code probed at `version`.
fn probed(version: &str) -> RunContext {
    run_context(
        Some(&eval_setup()),
        &[EvalHarness::of(
            HarnessId::ClaudeCode,
            Some(version.to_owned()),
        )],
    )
}

/// A model's efforts come from its catalog entry, else the spec's levels; a harness without
/// `effort_args` takes none.
#[test]
fn a_models_efforts_come_from_its_catalog_else_the_spec() {
    let effort = |word: &str| EvalEffort::new(word).unwrap_or_else(|error| panic!("{error}"));
    let haiku = CatalogModel {
        id: "claude-haiku-4-5".to_owned(),
        name: "Haiku 4.5".to_owned(),
        description: String::new(),
        efforts: Some(Vec::new()),
        default_effort: None,
    };
    let opus = CatalogModel {
        id: "opus".to_owned(),
        efforts: Some(vec![effort("low"), effort("max")]),
        ..haiku.clone()
    };
    let claude = EvalHarness::of(HarnessId::ClaudeCode, Some("2.1.332".to_owned()))
        .with_models(vec![opus, haiku]);
    assert!(claude.takes_effort());
    assert_eq!(claude.efforts_for("opus"), [effort("low"), effort("max")]);
    assert!(claude.efforts_for("claude-haiku-4-5").is_empty());
    let spec_levels = ["low", "medium", "high", "xhigh", "max"].map(effort);
    assert_eq!(claude.effort_levels(), spec_levels);
    assert_eq!(claude.efforts_for("typed-model"), spec_levels);

    let cursor = EvalHarness::of(HarnessId::Cursor, None);
    assert!(!cursor.takes_effort());
    assert!(cursor.efforts_for("anything").is_empty());
}

/// Run again runs every trial of `head` against the fixture's head anyway; another model for
/// this run reuses nothing stored on the eval's own, and the trials ask for it.
fn run_again_and_another_model_reuse_nothing(
    fixture: &Fixture,
    head: &RevisionId,
    environment: &EvalEnvironment,
) -> TestResult {
    let start = EvalRunStart {
        uplift: true,
        ..start_on(fixture, head, Some(fixture.head.clone()))
    };
    let run_again = plan_library(
        &fixture.runtime,
        &EvalRunStart {
            stored: engine::eval_checks::StoredResults::RunAgain,
            ..start.clone()
        },
        &eval_setup(),
        environment,
    )?;
    assert_eq!((run_again.work.trials(), run_again.reused_trials()), (3, 0));
    let mut opus = domain::eval_suite::ModelPins::default();
    opus.pin(HarnessId::ClaudeCode, "opus");
    let on_opus = plan_library(
        &fixture.runtime,
        &EvalRunStart {
            models: opus,
            ..start
        },
        &eval_setup(),
        environment,
    )?;
    assert_eq!((on_opus.work.trials(), on_opus.reused_trials()), (3, 0));
    assert_eq!(
        on_opus
            .request
            .models
            .get(&HarnessId::ClaudeCode)
            .map(String::as_str),
        Some("opus")
    );
    Ok(())
}

/// The Evals page's quick check of the (only) skill has nothing to run either: every cell is
/// stored on what it would run on.
fn page_reads_up_to_date(fixture: &Fixture) -> TestResult {
    let overview = read_overview(&fixture.runtime, &BTreeMap::new(), &probed("2.1.330"), 0)?;
    let card = &overview.skills[0];
    let manual = engine::eval_checks::manual_run(
        card,
        &[HarnessId::ClaudeCode],
        engine::eval_run::RunDepth::Standard,
    )
    .ok_or("the skill has a head")?;
    assert_eq!(manual.baseline, None, "nothing to compare");
    assert_eq!(
        engine::eval_reuse::cells_to_run(
            card,
            &EvalRunStart {
                depth: engine::eval_run::RunDepth::QuickCheck,
                ..manual
            }
        ),
        BTreeSet::new(),
        "the page says up to date too"
    );
    Ok(())
}

/// Stored results are reused by content: an eval-only save runs no baseline, the same run
/// again is up to date, a new SKILL.md runs only the head (the baseline and the run without
/// the skill reused, though another version stored the latter), an edited case runs only that
/// case, and a new harness version makes every result stale and runs it again.
#[test]
fn a_run_reuses_stored_results_and_runs_only_what_changed() -> TestResult {
    let fixture = library()?;
    let v2 = save_suite(&fixture, &two_cases("Write a haiku about snow."))?;
    let environment = EvalEnvironment::with_harnesses(
        vec![fake_claude(
            fixture.folder.path(),
            &printing(&[INIT, LOAD, RESULT]),
        )?],
        fixture.folder.path().join("scratch"),
    );
    let plan_for = |head: &RevisionId, baseline: &RevisionId, environment: &EvalEnvironment| {
        plan_library(
            &fixture.runtime,
            &EvalRunStart {
                uplift: true,
                ..start_on(&fixture, head, Some(baseline.clone()))
            },
            &eval_setup(),
            environment,
        )
    };
    let revision = |id: &RevisionId, case: &str| (Arm::Revision(id.clone()), case.to_owned());
    let no_skill = |case: &str| (Arm::NoSkill, case.to_owned());

    // An eval-only save delivers what the version before did: only the head runs.
    let plan = plan_for(&v2, &fixture.head, &environment)?;
    assert_eq!(
        cells_of(&plan),
        [
            revision(&v2, "asks"),
            revision(&v2, "writes"),
            no_skill("writes")
        ]
    );
    let finished = run_to_end(&fixture, plan, &environment)?;
    assert_eq!(
        (finished.trials, finished.check),
        (3, CheckResult::NotCompared)
    );

    // The same run again is up to date: nothing is planned, and nothing starts.
    let again = plan_for(&v2, &fixture.head, &environment)?;
    assert!(again.is_up_to_date());
    assert_eq!((again.work.trials(), again.reused_trials()), (0, 3));
    assert!(matches!(
        start(
            Arc::clone(&fixture.runtime),
            again,
            environment.clone(),
            WhenBusy::Refuse
        ),
        Err(EvalError::UpToDate)
    ));
    run_again_and_another_model_reuse_nothing(&fixture, &v2, &environment)?;
    page_reads_up_to_date(&fixture)?;

    // A new SKILL.md: the head runs, the baseline and the run without the skill are reused.
    let v3 = edit_skill(&fixture, "# Haiku\n\nCount the syllables.\n")?;
    let plan = plan_for(&v3, &v2, &environment)?;
    assert_eq!(
        cells_of(&plan),
        [revision(&v3, "asks"), revision(&v3, "writes")]
    );
    assert_eq!((plan.work.trials(), plan.reused_trials()), (2, 3));
    let finished = run_to_end(&fixture, plan, &environment)?;
    assert_eq!(
        (finished.trials, finished.check),
        (2, CheckResult::NoRegression),
        "the reused baseline is compared"
    );

    // An edited case runs that case alone, here and without the skill.
    let v4 = save_suite(&fixture, &two_cases("Write a haiku about frost."))?;
    let plan = plan_for(&v4, &v3, &environment)?;
    assert_eq!(
        cells_of(&plan),
        [revision(&v4, "writes"), no_skill("writes")]
    );
    run_to_end(&fixture, plan, &environment)?;

    // A new Claude Code: every result is stale, and runs again.
    let newer = EvalEnvironment::with_harnesses(
        vec![HarnessSetup {
            version: "2.1.331".to_owned(),
            ..fake_claude(fixture.folder.path(), &printing(&[INIT, LOAD, RESULT]))?
        }],
        fixture.folder.path().join("scratch"),
    );
    let plan = plan_for(&v4, &v3, &newer)?;
    assert_eq!(
        cells_of(&plan),
        [
            revision(&v4, "asks"),
            revision(&v4, "writes"),
            no_skill("writes")
        ]
    );
    let overview = read_overview(&fixture.runtime, &BTreeMap::new(), &probed("2.1.331"), 0)?;
    assert_eq!(
        overview.skills[0]
            .stale
            .iter()
            .map(|stale| (
                stale.ran.harness_version.as_str(),
                stale.now.harness_version.as_str()
            ))
            .collect::<Vec<_>>(),
        [("2.1.330", "2.1.331")]
    );
    Ok(())
}

/// The head with its eval saved, the head read as a run reads it, and an incoming update that
/// carries its own case and whose SKILL.md makes [`hanging_claude`] stop mid-turn.
fn head_and_hanging_update(
    fixture: &Fixture,
) -> TestResult<(
    RevisionId,
    eval_runner::arm::SkillUnderEval,
    eval_runner::arm::SkillUnderEval,
)> {
    let head_revision = save_suite(fixture, &two_cases("Write haiku.md"))?;
    let head = from_revision(read_revision(
        &fixture.runtime,
        &fixture.resource_id,
        &head_revision,
    )?)?;
    let file = |path: &str, content: &str| domain::upstream::UpstreamFile {
        path: path.to_owned(),
        content: content.as_bytes().to_vec(),
        executable: false,
    };
    let incoming = eval_runner::arm::from_upstream(
        &fixture.resource_id,
        "haiku-writer",
        "the-update",
        &[
            file(
                "SKILL.md",
                "---\nname: haiku-writer\ndescription: Writes haiku in 5-7-5 form. Use when the user asks for a haiku.\n---\n\n# Haiku\n\nThis update never-finishes.\n",
            ),
            file("evals/own/prompt.md", "Write a limerick."),
            file(
                "evals/own/graders/replies.md",
                "---\ntype: regex\npattern: ok\n---\n",
            ),
        ],
    )?;
    Ok((head_revision, head, incoming))
}

/// A fake Claude Code that answers for the head and, for the update
/// ([`head_and_hanging_update`]), starts its turn and never finishes it. A trial runs in its
/// workspace, beside the home its skill is delivered to.
fn hanging_claude(fixture: &Fixture) -> TestResult<EvalEnvironment> {
    let reply =
        r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"ok"}]}}"#;
    let script = format!(
        "if grep -rqs never-finishes ../home; then\n{}\nexit 1\nfi\n{}",
        printing(&[INIT]),
        printing(&[INIT, reply, RESULT])
    );
    Ok(EvalEnvironment::with_harnesses(
        vec![fake_claude(fixture.folder.path(), &script)?],
        fixture.folder.path().join("scratch"),
    ))
}

/// A before-update check asks the update what the head passes: the head's eval on both
/// versions, never the update's own `evals/`, which run after it, alone, as their own run.
#[test]
fn a_before_update_check_runs_the_head_s_cases_on_the_update() -> TestResult {
    let fixture = library()?;
    let (head_revision, head, incoming) = head_and_hanging_update(&fixture)?;
    let update = incoming.arm.arm();
    let head_digest = head
        .suite
        .as_ref()
        .ok_or("the head has an eval")?
        .digest()
        .clone();
    let own_digest = incoming
        .suite
        .as_ref()
        .ok_or("the update carries its own cases")?
        .digest()
        .clone();

    let (suite, arms) = update_check(head, incoming.clone());
    let suite = suite.ok_or("the check has cases")?;
    assert_eq!(
        suite.digest(),
        &head_digest,
        "the head's eval, not the update's"
    );
    assert_eq!(
        arms.iter().map(ArmInput::arm).collect::<Vec<_>>(),
        [Arm::Revision(head_revision), update.clone()]
    );
    let (own, own_arms) = own_cases(incoming).ok_or("the update's own cases run after")?;
    assert_eq!(own.digest(), &own_digest);
    assert_eq!(
        own_arms.iter().map(ArmInput::arm).collect::<Vec<_>>(),
        [update],
        "the update alone"
    );
    Ok(())
}

/// The "hang passes" regression: an update whose trials never finish (here each stops
/// mid-turn) leaves nothing graded against the head, yet the check is Unfinished and its
/// follow-up holds the update instead of applying it.
#[test]
fn a_before_update_check_whose_update_hangs_never_applies_it() -> TestResult {
    let fixture = library()?;
    let (head_revision, head, incoming) = head_and_hanging_update(&fixture)?;
    let update = incoming.arm.arm();
    let (suite, arms) = update_check(head, incoming);
    let suite = suite.ok_or("the check has cases")?;
    let environment = hanging_claude(&fixture)?;
    let writes = CaseId::try_new("writes")?;
    let start = EvalRunStart {
        harnesses: vec![HarnessId::ClaudeCode],
        trigger: EvalTrigger::BeforeUpdate,
        cases: vec![writes.clone()],
        subject: RunSubject::IncomingUpdate,
        ..start_on(&fixture, &head_revision, None)
    };
    let options = run_options(
        &start,
        &eval_setup(),
        start.cases.clone(),
        engine::eval_run::RunDepth::QuickCheck,
    );
    let plan = plan_arms(
        suite,
        arms,
        &options,
        &engine::eval_run::RunCells::All,
        None,
        &[],
        &environment,
    )?;
    let outcome = run(
        &plan,
        &environment,
        SignedOutRuns::Pause,
        &AtomicBool::new(false),
        &mut |_| {},
    );
    let unfinished = TrialOutcome::Fail {
        failed: vec![domain::eval_result::GraderFailure {
            check: engine::eval_ending::UNFINISHED_CHECK.to_owned(),
            observed: "stopped with exit code 1".to_owned(),
        }],
    };
    // The first pass moved the case, but one case can't flip Task's answer, so no confirm
    // trials follow (adaptive confirm): one trial each, and the update's never finishes.
    let outcomes_of = |arm: &Arm| -> Vec<TrialOutcome> {
        outcome
            .report
            .trials
            .iter()
            .filter(|trial| trial.arm == *arm)
            .map(|trial| trial.outcome.clone())
            .collect()
    };
    assert!(
        outcome
            .report
            .trials
            .iter()
            .all(|trial| trial.case_id == writes),
        "only the head's regression case"
    );
    assert_eq!(
        outcomes_of(&Arm::Revision(head_revision)),
        vec![TrialOutcome::Pass; 1]
    );
    assert_eq!(outcomes_of(&update), vec![unfinished; 1]);
    let check = plan.check(&outcome.report);
    assert_eq!(
        check,
        CheckResult::Unfinished(engine::eval_checks::UnfinishedTrials {
            count: 1,
            how: engine::eval_checks::HowUnfinished::Stopped,
        })
    );
    assert_eq!(
        check.follow_up(
            RunSubject::IncomingUpdate,
            outcome.status,
            &fixture.resource_id
        ),
        Some(LibraryMutation::SetUpstreamUpdates {
            resource_id: fixture.resource_id.clone(),
            updates: engine::upstream::FollowUpdates::Unfinished,
        }),
        "the update waits"
    );
    Ok(())
}

/// A probe answer serves every later probe while it is fresh, so a run start and its judge
/// don't start the harness's version command again; a stale or forgotten answer is probed
/// again, and a "not installed" answer is kept like any other.
#[test]
fn a_harness_probe_is_kept_while_fresh_and_asked_again_once_stale_or_forgotten() {
    let cache = ProbeCache::default();
    let asked = std::cell::Cell::new(0);
    let env = |_: &str| None;
    let not_installed = |harness: HarnessId, _: Env<'_>| {
        asked.set(asked.get() + 1);
        Err(ProbeError::NotInstalled {
            harness,
            command: "codex".to_owned(),
        })
    };
    let start = std::time::Instant::now();
    for _ in 0..3 {
        assert!(
            cache
                .probe_at(HarnessId::Codex, &env, start, not_installed)
                .is_err()
        );
    }
    assert_eq!(asked.get(), 1, "one version command for three asks");
    let _ = cache.probe_at(
        HarnessId::Codex,
        &env,
        start + PROBE_FRESH_FOR,
        not_installed,
    );
    assert_eq!(asked.get(), 2, "stale: asked again");
    cache.forget();
    let _ = cache.probe_at(
        HarnessId::Codex,
        &env,
        start + PROBE_FRESH_FOR,
        not_installed,
    );
    assert_eq!(asked.get(), 3, "forgotten: asked again");
}

/// A run queued behind a run of the same skill is planned again once it has the lane: what the
/// run before it stored is reused, so a run whose every trial was stored meanwhile is up to
/// date and starts nothing.
#[test]
fn a_queued_run_is_planned_again_when_its_turn_comes() -> TestResult {
    let fixture = library()?;
    let environment = EvalEnvironment::with_harnesses(
        vec![fake_claude(
            fixture.folder.path(),
            &printing(&[INIT, LOAD, RESULT]),
        )?],
        fixture.folder.path().join("scratch"),
    );
    let plan = || {
        plan_library(
            &fixture.runtime,
            &start_of(&fixture, None),
            &eval_setup(),
            &environment,
        )
    };
    let (first, second) = (plan()?, plan()?);
    assert!(
        !second.is_up_to_date(),
        "nothing stored when it was planned"
    );
    // Both wait behind another run, as the person's runs do.
    let lane = fixture.runtime.scheduler().eval_lane().clone();
    let blocker = lane.admit(EvalRunId::try_new("blocker")?, RunLabel::default())?;
    let queue = |plan| {
        start(
            Arc::clone(&fixture.runtime),
            plan,
            environment.clone(),
            WhenBusy::Queue,
        )
    };
    let (first, second) = (queue(first)?, queue(second)?);
    drop(blocker);
    assert!(matches!(
        events_until_finished(&first).pop(),
        Some(EvalRunEvent::Finished(Ok(_)))
    ));
    let ended = events_until_finished(&second);
    assert!(
        matches!(
            ended.as_slice(),
            [EvalRunEvent::Finished(Err(EvalRunFailure {
                kind: EvalRunFailureKind::UpToDate,
                ..
            }))]
        ),
        "{ended:?}"
    );
    Ok(())
}
