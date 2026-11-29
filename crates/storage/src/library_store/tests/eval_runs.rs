//! Eval runs: recorded as they go (begun, each trial, ended), read back exactly, transcripts
//! kept only for the newest run of each case, interrupted when found still running, and
//! cleared without touching anything else.

use super::*;
use domain::eval_result::{Arm, GraderFailure, TrialMetrics, TrialOutcome};
use domain::eval_run::{EvalRunId, EvalRunStatus, EvalTrigger, TryStepKind};
use domain::eval_suite::{CaseDigest, CaseId, DeliveredDigest, SuiteDigest, TrialKind};
use domain::harness::HarnessId;
use domain::revision::RevisionOrigin;
use engine::eval_records::{EvalArmRecord, EvalRunRecord, EvalTrialRecord, Transcript};

fn run_id(value: &str) -> EvalRunId {
    EvalRunId::try_new(value).unwrap_or_else(|error| panic!("{error:?}: valid run id"))
}

/// Records `run` as the runtime does, all at once: begun planning its trials, each trial, then
/// its status.
fn record(store: &mut LibraryStore, run: &EvalRunRecord) -> Result<(), LibraryError> {
    let planned = run
        .arms
        .iter()
        .flat_map(crate::library_store::evals::planned_of)
        .collect();
    store.record_whole_eval_run(run, planned)
}

fn case_digest() -> CaseDigest {
    CaseDigest::try_new(format!("sha256:{}", "c".repeat(64)))
        .unwrap_or_else(|error| panic!("{error:?}: valid case digest"))
}

fn run(resource_id: &ResourceId, run_id: &str, started_at_ms: i64) -> EvalRunRecord {
    let revision = Arm::Revision(
        domain::identifiers::RevisionId::try_new(format!("sha256:{}", "a".repeat(64)))
            .unwrap_or_else(|error| panic!("{error:?}: {}", "valid revision id")),
    );
    let trial = |trial_no: u32, outcome: TrialOutcome| EvalTrialRecord {
        effort: None,
        case_id: CaseId::try_new("asks")
            .unwrap_or_else(|error| panic!("{error:?}: {}", "valid case id")),
        kind: TrialKind::Task,
        trial_no,
        outcome,
        metrics: TrialMetrics {
            input_tokens: Some(100),
            output_tokens: Some(20),
            commands: 1,
            duration_ms: 900,
        },
        transcript: Transcript::recorded(format!("{{\"trial\":{trial_no}}}\n").into_bytes()),
        steps: vec![engine::eval_trial::TryStep {
            kind: TryStepKind::Command,
            text: "npm test".to_owned(),
            exit_code: Some(1),
        }],
        case_digest: case_digest(),
        model: Some("claude-haiku-4-5".to_owned()),
        judge_model: None,
    };
    EvalRunRecord {
        run_id: self::run_id(run_id),
        resource_id: resource_id.clone(),
        started_at_ms,
        finished_at_ms: started_at_ms + 10,
        trigger: EvalTrigger::Manual,
        started_by: None,
        status: EvalRunStatus::Done,
        reused: Vec::new(),
        arms: vec![EvalArmRecord {
            asked_effort: None,
            delivered_digest: delivered(&revision),
            arm: revision,
            harness: HarnessId::ClaudeCode,
            model: "claude-haiku-4-5".to_owned(),
            asked_model: Some("haiku".to_owned()),
            harness_version: "2.1.330".to_owned(),
            suite_digest: SuiteDigest::try_new(format!("sha256:{}", "b".repeat(64)))
                .unwrap_or_else(|error| panic!("{error:?}: valid suite digest")),
            trials: vec![
                trial(1, TrialOutcome::Pass),
                trial(
                    2,
                    TrialOutcome::Fail {
                        failed: vec![GraderFailure {
                            check: "the skill loads".to_owned(),
                            observed: "the skill didn't load".to_owned(),
                        }],
                    },
                ),
            ],
        }],
    }
}

#[test]
fn an_agent_run_reads_back_with_the_agent_that_started_it() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Haiku", "# Haiku\n"))?;
    let resource_id = ResourceId::try_new(resource.id.clone())?;
    let mut store = LibraryStore::open(root.path())?;
    let agent = EvalRunRecord {
        trigger: EvalTrigger::Agent,
        started_by: Some("agent:claude-code".to_owned()),
        ..run(&resource_id, "agent-run", 1_000)
    };
    record(&mut store, &agent)?;
    let read = store.eval_runs(Some(&resource_id), 10)?;
    assert_eq!(
        read.iter()
            .map(|run| (run.trigger, run.started_by.as_deref()))
            .collect::<Vec<_>>(),
        [(EvalTrigger::Agent, Some("agent:claude-code"))]
    );
    Ok(())
}

#[test]
fn eval_runs_round_trip_and_keep_only_the_newest_transcripts()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Haiku", "# Haiku\n"))?;
    let resource_id = ResourceId::try_new(resource.id.clone())?;
    let mut store = LibraryStore::open(root.path())?;

    let first = run(&resource_id, "run-1", 1_000);
    record(&mut store, &first)?;
    let read = store.eval_runs(Some(&resource_id), 10)?;
    assert_eq!(read.len(), 1);
    let arm = &read[0].arms[0];
    assert_eq!(arm.counts()[&CaseId::try_new("asks")?].passes(), 1);
    assert_eq!(arm.trials[1].outcome, first.arms[0].trials[1].outcome);
    assert!(
        arm.trials
            .iter()
            .all(|trial| trial.transcript == Transcript::Kept)
    );
    assert_eq!(
        arm.trials[0].steps, first.arms[0].trials[0].steps,
        "steps round-trip"
    );
    assert_eq!(
        store.eval_transcript(
            &run_id("run-1"),
            &arm.arm,
            HarnessId::ClaudeCode,
            &CaseId::try_new("asks")?,
            1
        )?,
        Some(b"{\"trial\":1}\n".to_vec())
    );

    record(&mut store, &run(&resource_id, "run-2", 2_000))?;
    let read = store.eval_runs(Some(&resource_id), 10)?;
    assert_eq!(
        read.iter()
            .map(|run| run.run_id.as_str())
            .collect::<Vec<_>>(),
        ["run-2", "run-1"],
        "newest first"
    );
    assert!(
        read[1].arms[0]
            .trials
            .iter()
            .all(|trial| trial.transcript == Transcript::NotKept),
        "a newer run of the same case releases the older transcripts"
    );
    assert_eq!(
        fs::read_dir(root.path().join("eval-transcripts"))?.count(),
        2,
        "only the newest run's files remain"
    );

    assert_eq!(store.clear_eval_results()?, 2);
    assert!(store.eval_runs(None, 10)?.is_empty());
    assert!(!root.path().join("eval-transcripts").exists());
    Ok(())
}

/// What `run`'s first arm stores for each of its trials.
fn trial_write(
    run: &EvalRunRecord,
    trial: usize,
    ended_at_ms: i64,
) -> engine::eval_records::EvalTrialWrite {
    let arm = &run.arms[0];
    engine::eval_records::EvalTrialWrite {
        run_id: run.run_id.clone(),
        ended_at_ms,
        arm: engine::eval_records::EvalArmKey {
            asked_effort: None,
            arm: arm.arm.clone(),
            harness: arm.harness,
            model: arm.model.clone(),
            asked_model: arm.asked_model.clone(),
            harness_version: arm.harness_version.clone(),
            suite_digest: arm.suite_digest.clone(),
            delivered_digest: arm.delivered_digest.clone(),
        },
        trial: arm.trials[trial].clone(),
    }
}

fn begin_of(run: &EvalRunRecord) -> engine::eval_records::EvalRunBegin {
    engine::eval_records::EvalRunBegin {
        run_id: run.run_id.clone(),
        resource_id: run.resource_id.clone(),
        started_at_ms: run.started_at_ms,
        trigger: run.trigger,
        started_by: run.started_by.clone(),
        planned: crate::library_store::evals::planned_of(&run.arms[0]),
        reused: run.reused.clone(),
    }
}

#[test]
fn a_run_is_recorded_as_it_goes_and_ends_once() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Haiku", "# Haiku\n"))?;
    let resource_id = ResourceId::try_new(resource.id.clone())?;
    let mut store = LibraryStore::open(root.path())?;
    let run = run(&resource_id, "run-1", 1_000);
    store.begin_eval_run(&begin_of(&run))?;
    let started = store.eval_latest_results()?;
    assert_eq!(
        (
            started.runs[0].status,
            started.runs[0].recorded,
            started.runs[0].planned.len()
        ),
        (EvalRunStatus::Running, 0, 2),
        "a run is recorded running before any trial ends"
    );

    store.record_eval_trial(&trial_write(&run, 0, 1_004))?;
    let read = store.eval_runs(Some(&resource_id), 10)?;
    assert_eq!(
        (
            read[0].status,
            read[0].finished_at_ms,
            read[0].arms[0].trials.len()
        ),
        (EvalRunStatus::Running, 1_004, 1),
        "each trial is stored as it ends; a running run's finish is its newest trial's"
    );
    assert_eq!(read[0].arms[0].trials[0], {
        let mut stored = run.arms[0].trials[0].clone();
        stored.transcript = Transcript::Kept;
        stored
    });
    assert_eq!(
        (
            &read[0].arms[0].delivered_digest,
            read[0].arms[0].model.as_str(),
            read[0].arms[0].asked_model.as_deref()
        ),
        (
            &run.arms[0].delivered_digest,
            "claude-haiku-4-5",
            Some("haiku")
        ),
        "the arm row keeps what it delivered, the model it ran on and the one asked for"
    );

    let end = |status| engine::eval_records::EvalRunEnd {
        run_id: run.run_id.clone(),
        finished_at_ms: 1_010,
        status,
    };
    store.finish_eval_run(&end(EvalRunStatus::Cancelled))?;
    let read = store.eval_runs(Some(&resource_id), 10)?;
    assert_eq!(
        (
            read[0].status,
            read[0].finished_at_ms,
            read[0].arms[0].trials.len()
        ),
        (EvalRunStatus::Cancelled, 1_010, 1),
        "a cancelled run keeps the trials it finished"
    );
    assert!(matches!(
        store.finish_eval_run(&end(EvalRunStatus::Done)),
        Err(LibraryError::Invalid(_))
    ));
    assert!(matches!(
        store.record_eval_trial(&trial_write(&run, 1, 1_011)),
        Err(LibraryError::Invalid(_))
    ));
    Ok(())
}

#[test]
fn a_run_that_never_ended_is_interrupted_with_its_trials_and_an_empty_one_goes()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Haiku", "# Haiku\n"))?;
    let resource_id = ResourceId::try_new(resource.id.clone())?;
    let quit = run(&resource_id, "quit", 1_000);
    let empty = run(&resource_id, "empty", 2_000);
    let live = run(&resource_id, "live", 3_000);
    {
        let mut store = LibraryStore::open(root.path())?;
        store.begin_eval_run(&begin_of(&quit))?;
        store.record_eval_trial(&trial_write(&quit, 0, 1_001))?;
        store.begin_eval_run(&begin_of(&empty))?;
        store.begin_eval_run(&begin_of(&live))?;
        store.record_eval_trial(&trial_write(&live, 0, 3_001))?;
    }
    // The app quit; it opens the Library again while running `live`, and finds the rest stale.
    let mut store = LibraryStore::open(root.path())?;
    let running = store.eval_latest_results()?.running;
    assert_eq!(
        running.iter().map(EvalRunId::as_str).collect::<Vec<_>>(),
        ["empty", "live", "quit"]
    );
    let stale: Vec<EvalRunId> = running
        .into_iter()
        .filter(|run_id| *run_id != live.run_id)
        .collect();
    assert_eq!(store.interrupt_eval_runs(&stale)?, 1);
    let statuses: Vec<(String, EvalRunStatus, usize)> = store
        .eval_runs(Some(&resource_id), 10)?
        .into_iter()
        .map(|run| {
            let trials = run.arms.iter().map(|arm| arm.trials.len()).sum();
            (run.run_id.as_str().to_owned(), run.status, trials)
        })
        .collect();
    assert_eq!(
        statuses,
        [
            ("live".to_owned(), EvalRunStatus::Running, 1),
            ("quit".to_owned(), EvalRunStatus::Interrupted, 1),
        ],
        "the empty run measured nothing and is gone"
    );
    let latest = store.eval_latest_results()?;
    assert_eq!(
        latest.arms.len(),
        1,
        "the live run is the newest of the cell"
    );
    assert_eq!(latest.running, std::slice::from_ref(&live.run_id));
    assert_eq!(
        store.interrupt_eval_runs(&stale)?,
        0,
        "an interrupted run stays so"
    );
    Ok(())
}

#[test]
fn a_trial_that_cannot_be_recorded_leaves_no_transcript() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Haiku", "# Haiku\n"))?;
    let resource_id = ResourceId::try_new(resource.id.clone())?;
    let mut store = LibraryStore::open(root.path())?;
    let unknown = ResourceId::try_new("no-such-skill")?;
    assert!(
        matches!(
            store.begin_eval_run(&begin_of(&run(&unknown, "orphan", 1_000))),
            Err(LibraryError::Sqlite { .. })
        ),
        "a run of an unknown Resource is refused by its foreign key"
    );
    let run = run(&resource_id, "run-1", 1_000);
    store.begin_eval_run(&begin_of(&run))?;
    store.record_eval_trial(&trial_write(&run, 0, 1_001))?;
    assert!(
        matches!(
            store.record_eval_trial(&trial_write(&run, 0, 1_002)),
            Err(LibraryError::Sqlite { .. })
        ),
        "the same trial twice is refused by its key"
    );
    assert_eq!(
        fs::read_dir(root.path().join("eval-transcripts"))?.count(),
        1,
        "the file written for the refused trial is removed"
    );
    assert!(matches!(
        store.record_eval_trial(&trial_write(&run, 1, 999)),
        Err(LibraryError::Invalid(_))
    ));
    Ok(())
}

#[test]
fn recording_a_run_sweeps_transcripts_no_trial_names() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Haiku", "# Haiku\n"))?;
    let resource_id = ResourceId::try_new(resource.id.clone())?;
    let mut store = LibraryStore::open(root.path())?;
    record(&mut store, &run(&resource_id, "run-1", 1_000))?;
    // A crash between writing a trial's file and committing its row leaves it behind.
    let folder = root.path().join("eval-transcripts");
    fs::write(folder.join("crashed-0.jsonl"), b"{}\n")?;
    record(&mut store, &run(&resource_id, "run-2", 2_000))?;
    let mut left: Vec<String> = fs::read_dir(&folder)?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_, _>>()?;
    left.sort();
    assert_eq!(left, ["run-2-0.jsonl", "run-2-1.jsonl"]);
    Ok(())
}

#[test]
fn eval_skills_list_skills_with_runs_and_their_versions() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Haiku", "# Haiku\n"))?;
    let resource_id = ResourceId::try_new(resource.id.clone())?;
    let mut store = LibraryStore::open(root.path())?;
    assert!(
        store.eval_skills()?.is_empty(),
        "no suite and no runs: not listed"
    );

    record(&mut store, &run(&resource_id, "run-1", 1_000))?;
    let skills = store.eval_skills()?;
    assert_eq!(skills.len(), 1);
    assert!(!skills[0].has_suite);
    let head = skills[0].head().ok_or("a head version")?;
    assert_eq!(head.number, 1);
    assert!(skills[0].previous().is_none());

    let revision = store.eval_revision(&resource_id, &head.revision_id)?;
    assert_eq!(revision.files.len(), 1);
    assert_eq!(
        revision.files[0].1, b"# Haiku\n",
        "the stored entrypoint, byte for byte"
    );
    let other = ResourceId::try_new("someone-else")?;
    assert!(store.eval_revision(&other, &head.revision_id).is_err());
    Ok(())
}

#[test]
fn saving_tests_makes_a_new_version_and_leaves_the_skill_alone()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Haiku", "# Haiku\n"))?;
    let resource_id = ResourceId::try_new(resource.id.clone())?;
    let head = LibraryStore::open(root.path())?
        .eval_skills_including_untested()?
        .remove(0)
        .head()
        .ok_or("a head")?
        .revision_id
        .clone();
    let authoring = crate::authoring::ResourceAuthoring::default();
    let files = vec![
        (
            "evals/asks/prompt.md".to_owned(),
            b"Write a haiku.\n".to_vec(),
        ),
        (
            "evals/asks/graders/01.md".to_owned(),
            b"---\ntype: skill_loaded\nexpect: should-load\n---\n".to_vec(),
        ),
    ];
    authoring.save_eval_suite(
        root.path(),
        &resource_id,
        &files,
        &head,
        RevisionOrigin::ChangedByAgent {
            agent: "claude-code".to_owned(),
        },
    )?;
    assert_eq!(
        crate::test_support::revision_origins(root.path(), resource_id.as_str())?.first(),
        Some(&Some(RevisionOrigin::ChangedByAgent {
            agent: "claude-code".to_owned()
        })),
        "the save is recorded as the agent's"
    );

    let store = LibraryStore::open(root.path())?;
    let skills = store.eval_skills()?;
    assert_eq!(skills.len(), 1, "a skill with tests is listed");
    assert!(skills[0].has_suite);
    let new_head = skills[0].head().ok_or("a head")?;
    assert_eq!(new_head.number, 2, "saving tests makes a new version");
    let revision = store.eval_revision(&resource_id, &new_head.revision_id)?;
    let paths: Vec<&str> = revision
        .files
        .iter()
        .map(|(file, _)| file.relative_path.as_str())
        .collect();
    assert_eq!(
        paths,
        [
            "SKILL.md",
            "evals/asks/graders/01.md",
            "evals/asks/prompt.md"
        ]
    );
    assert_eq!(
        revision.files[0].1, b"# Haiku\n",
        "the skill itself is unchanged"
    );

    assert!(
        authoring
            .save_eval_suite(
                root.path(),
                &resource_id,
                &files,
                &head,
                RevisionOrigin::EditedInKitling
            )
            .is_err(),
        "a stale head is refused"
    );
    let outside = vec![("SKILL.md".to_owned(), b"replaced".to_vec())];
    assert!(
        authoring
            .save_eval_suite(
                root.path(),
                &resource_id,
                &outside,
                &new_head.revision_id,
                RevisionOrigin::EditedInKitling
            )
            .is_err()
    );
    Ok(())
}

fn revision_id(letter: char) -> domain::identifiers::RevisionId {
    domain::identifiers::RevisionId::try_new(format!("sha256:{}", letter.to_string().repeat(64)))
        .unwrap_or_else(|error| panic!("{error:?}: valid revision id"))
}

fn failed() -> TrialOutcome {
    TrialOutcome::Fail {
        failed: vec![GraderFailure {
            check: "the skill loads".to_owned(),
            observed: "the skill didn't load".to_owned(),
        }],
    }
}

/// One arm on `harness` whose `cases` ran their outcomes in order; transcripts are kept when
/// `keep`.
fn arm_record(
    arm: Arm,
    harness: HarnessId,
    cases: &[(&str, &[bool])],
    keep: bool,
) -> EvalArmRecord {
    let trials = cases
        .iter()
        .flat_map(|(case, outcomes)| {
            outcomes.iter().enumerate().map(move |(index, passed)| {
                let trial_no = u32::try_from(index + 1).unwrap_or(u32::MAX);
                EvalTrialRecord {
                    effort: None,
                    case_id: CaseId::try_new(*case)
                        .unwrap_or_else(|error| panic!("{error:?}: valid case id")),
                    kind: TrialKind::Task,
                    trial_no,
                    outcome: if *passed {
                        TrialOutcome::Pass
                    } else {
                        failed()
                    },
                    metrics: TrialMetrics {
                        input_tokens: Some(u64::from(trial_no) * 10),
                        output_tokens: None,
                        commands: trial_no,
                        duration_ms: 50,
                    },
                    transcript: if keep {
                        Transcript::recorded(format!("{case}-{trial_no}\n").into_bytes())
                    } else {
                        Transcript::NotKept
                    },
                    steps: vec![
                        engine::eval_trial::TryStep {
                            kind: TryStepKind::Reply,
                            text: format!("{case} {trial_no}"),
                            exit_code: None,
                        },
                        engine::eval_trial::TryStep {
                            kind: TryStepKind::Command,
                            text: "cargo test".to_owned(),
                            exit_code: Some(i32::from(!*passed)),
                        },
                    ],
                    case_digest: case_digest(),
                    model: Some(format!("{}-model", harness.wire_value())),
                    judge_model: None,
                }
            })
        })
        .collect();
    EvalArmRecord {
        asked_effort: None,
        delivered_digest: delivered(&arm),
        arm,
        harness,
        model: format!("{}-model", harness.wire_value()),
        asked_model: None,
        harness_version: "1.0.0".to_owned(),
        suite_digest: SuiteDigest::try_new(format!("sha256:{}", "b".repeat(64)))
            .unwrap_or_else(|error| panic!("{error:?}: valid suite digest")),
        trials,
    }
}

/// What `arm` delivers in these tests: each Revision its own files, named by its id.
fn delivered(arm: &Arm) -> DeliveredDigest {
    match arm {
        Arm::Revision(revision) => DeliveredDigest::try_new(revision.as_str())
            .unwrap_or_else(|error| panic!("{error:?}: valid delivered digest")),
        Arm::NoSkill => DeliveredDigest::nothing(),
    }
}

fn run_of(
    resource_id: &ResourceId,
    run_id: &str,
    started_at_ms: i64,
    arms: Vec<EvalArmRecord>,
) -> EvalRunRecord {
    EvalRunRecord {
        run_id: self::run_id(run_id),
        resource_id: resource_id.clone(),
        started_at_ms,
        finished_at_ms: started_at_ms + 5,
        trigger: EvalTrigger::Manual,
        started_by: None,
        status: EvalRunStatus::Done,
        arms,
        reused: Vec::new(),
    }
}

/// `record` as it reads back: arms by (harness, arm), trials by (case, trial), and kept
/// transcripts as `Kept`.
fn as_read(record: &EvalRunRecord) -> EvalRunRecord {
    let mut read = record.clone();
    read.arms.sort_by(|a, b| {
        (a.harness.wire_value(), a.arm.wire_value())
            .cmp(&(b.harness.wire_value(), b.arm.wire_value()))
    });
    for arm in &mut read.arms {
        arm.trials
            .sort_by(|a, b| (&a.case_id, a.trial_no).cmp(&(&b.case_id, b.trial_no)));
        for trial in &mut arm.trials {
            if matches!(trial.transcript, Transcript::ToKeep(_)) {
                trial.transcript = Transcript::Kept;
            }
        }
    }
    read
}

/// Two skills, several runs each with several arms on two harnesses, several cases and tries.
fn several_runs(
    root: &Path,
) -> Result<(ResourceId, ResourceId, Vec<EvalRunRecord>), Box<dyn std::error::Error>> {
    let alpha = ResourceId::try_new(
        create_test_resource(root, skill_input("Alpha", "# Alpha\n"))?
            .id
            .clone(),
    )?;
    let beta = ResourceId::try_new(
        create_test_resource(root, skill_input("beta", "# Beta\n"))?
            .id
            .clone(),
    )?;
    let (ra, rb) = (
        Arm::Revision(revision_id('a')),
        Arm::Revision(revision_id('c')),
    );
    let runs = vec![
        run_of(
            &alpha,
            "alpha-1",
            1_000,
            vec![
                arm_record(
                    ra.clone(),
                    HarnessId::Codex,
                    &[("b-case", &[true, false]), ("a-case", &[true])],
                    false,
                ),
                arm_record(
                    Arm::NoSkill,
                    HarnessId::ClaudeCode,
                    &[("b-case", &[false, false])],
                    false,
                ),
                arm_record(
                    ra.clone(),
                    HarnessId::ClaudeCode,
                    &[("a-case", &[true, true, false])],
                    false,
                ),
            ],
        ),
        run_of(
            &beta,
            "beta-1",
            1_500,
            vec![arm_record(
                rb,
                HarnessId::ClaudeCode,
                &[("only", &[true, false])],
                true,
            )],
        ),
        run_of(
            &alpha,
            "alpha-2",
            2_000,
            vec![
                arm_record(
                    Arm::NoSkill,
                    HarnessId::ClaudeCode,
                    &[("b-case", &[true])],
                    true,
                ),
                arm_record(
                    ra,
                    HarnessId::ClaudeCode,
                    &[("a-case", &[false]), ("b-case", &[true])],
                    true,
                ),
            ],
        ),
    ];
    Ok((alpha, beta, runs))
}

#[test]
fn eval_runs_read_back_every_run_arm_and_trial_in_order() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    let (alpha, beta, runs) = several_runs(root.path())?;
    let mut store = LibraryStore::open(root.path())?;
    for run in &runs {
        record(&mut store, run)?;
    }
    let newest_first: Vec<EvalRunRecord> = runs.iter().rev().map(as_read).collect();
    assert_eq!(store.eval_runs(None, 10)?, newest_first);
    assert_eq!(store.eval_runs(None, 2)?, newest_first[..2]);
    assert_eq!(
        store.eval_runs(Some(&alpha), 10)?,
        [newest_first[0].clone(), newest_first[2].clone()]
    );
    assert_eq!(store.eval_runs(Some(&beta), 10)?, [newest_first[1].clone()]);
    Ok(())
}

#[test]
fn steps_are_stored_as_the_same_json() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Haiku", "# Haiku\n"))?;
    let resource_id = ResourceId::try_new(resource.id.clone())?;
    let mut store = LibraryStore::open(root.path())?;
    record(&mut store, &run(&resource_id, "run-1", 1_000))?;
    let stored: String = store.connection.query_row(
        "SELECT steps_json FROM eval_trials WHERE run_id = 'run-1' AND trial_no = 1",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(
        stored,
        r#"[{"exitCode":1,"kind":"command","text":"npm test"}]"#
    );
    Ok(())
}

/// Makes each of `members` follow one git source at `baseline`, with its updates paused for the
/// reason given and an update held at the digest given.
fn follow_source(
    store: &LibraryStore,
    baseline: &str,
    members: &[(&ResourceId, &str, &str)],
) -> Result<(), Box<dyn std::error::Error>> {
    let kind = serde_json::to_string(&domain::upstream::UpstreamSourceKind::Git {
        url: domain::upstream::SourceUrl::parse("https://github.com/acme/skills")?,
        path: None,
        reference: None,
    })?;
    store.connection.execute(
        "INSERT INTO upstream_sources (source_id, kind, kind_json, pin_commit,
             pin_upstream_digest, added_at_ms) VALUES ('source-1', 'git', ?1, ?2, ?3, 0)",
        params![kind, "a".repeat(40), baseline],
    )?;
    for (resource, paused, held) in members {
        store.connection.execute(
            "INSERT INTO upstream_members (resource_id, source_id, upstream_path, baseline_digest)
             VALUES (?1, 'source-1', ?1, ?2)",
            params![resource.as_str(), baseline],
        )?;
        store.connection.execute(
            "INSERT INTO upstream_member_updates (resource_id, paused, held_digest)
             VALUES (?1, ?2, ?3)",
            params![resource.as_str(), paused, held],
        )?;
    }
    Ok(())
}

#[test]
fn eval_skills_list_each_skill_with_its_versions_checks_and_waiting_update()
-> Result<(), Box<dyn std::error::Error>> {
    use engine::eval_records::{CheckSwitch, EvalChecks, EvalSkill, EvalVersion};
    let root = tempdir()?;
    let (alpha, beta, runs) = several_runs(root.path())?;
    let gamma = ResourceId::try_new(
        create_test_resource(root.path(), skill_input("gamma", "# Gamma\n"))?
            .id
            .clone(),
    )?;
    let first_head = |id: &ResourceId| -> Result<EvalVersion, Box<dyn std::error::Error>> {
        Ok(LibraryStore::open(root.path())?
            .eval_skills_including_untested()?
            .into_iter()
            .find(|skill| &skill.resource_id == id)
            .and_then(|skill| skill.head().cloned())
            .ok_or("a head")?)
    };
    let alpha_v1 = first_head(&alpha)?;
    let beta_v1 = first_head(&beta)?;
    let gamma_v1 = first_head(&gamma)?;
    // Alpha gains tests (a second version); beta only has runs; gamma has neither.
    let suite = vec![
        ("evals/asks/prompt.md".to_owned(), b"Write.\n".to_vec()),
        (
            "evals/asks/graders/01.md".to_owned(),
            b"---\ntype: skill_loaded\nexpect: should-load\n---\n".to_vec(),
        ),
    ];
    crate::authoring::ResourceAuthoring::default().save_eval_suite(
        root.path(),
        &alpha,
        &suite,
        &alpha_v1.revision_id,
        RevisionOrigin::EditedInKitling,
    )?;
    let alpha_v2 = first_head(&alpha)?;
    let mut store = LibraryStore::open(root.path())?;
    for run in runs.iter().filter(|run| run.resource_id == beta) {
        record(&mut store, run)?;
    }
    let alpha_checks = EvalChecks {
        on_save: CheckSwitch::On,
        before_update: CheckSwitch::Off,
        kept_revision: Some(alpha_v2.revision_id.clone()),
    };
    store.set_eval_checks(&alpha, &alpha_checks)?;
    // Beta follows a source whose update waits because a check found it worse; Alpha's paused
    // update was kept at another baseline, so nothing waits.
    let baseline = "sha256:".to_owned() + &"e".repeat(64);
    let other = "sha256:".to_owned() + &"f".repeat(64);
    follow_source(
        &store,
        &baseline,
        &[
            (&beta, "regressed", &baseline),
            (&alpha, "checking", &other),
        ],
    )?;

    let alpha_skill = EvalSkill {
        resource_id: alpha.clone(),
        name: "Alpha".to_owned(),
        has_suite: true,
        ran: false,
        versions: vec![alpha_v2, alpha_v1],
        checks: alpha_checks,
        update_waiting: None,
        from_source: true,
    };
    let beta_skill = EvalSkill {
        resource_id: beta.clone(),
        name: "beta".to_owned(),
        has_suite: false,
        ran: true,
        versions: vec![beta_v1],
        checks: EvalChecks::default(),
        update_waiting: Some(engine::upstream::PauseReason::Regressed),
        from_source: true,
    };
    let gamma_skill = EvalSkill {
        resource_id: gamma,
        name: "gamma".to_owned(),
        has_suite: false,
        ran: false,
        versions: vec![gamma_v1],
        checks: EvalChecks::default(),
        update_waiting: None,
        from_source: false,
    };
    assert_eq!(
        store.eval_skills()?,
        [alpha_skill.clone(), beta_skill.clone()],
        "by name, ignoring case; gamma has no tests and no runs"
    );
    assert_eq!(
        store.eval_skills_including_untested()?,
        [alpha_skill, beta_skill, gamma_skill]
    );
    Ok(())
}

#[test]
fn a_skill_keeps_its_card_however_many_newer_runs_other_skills_have()
-> Result<(), Box<dyn std::error::Error>> {
    use engine::eval_overview::build_overview;
    use std::collections::BTreeMap;
    let root = tempdir()?;
    let quiet = ResourceId::try_new(
        create_test_resource(root.path(), skill_input("Quiet", "# Quiet\n"))?
            .id
            .clone(),
    )?;
    let busy = ResourceId::try_new(
        create_test_resource(root.path(), skill_input("Busy", "# Busy\n"))?
            .id
            .clone(),
    )?;
    let mut store = LibraryStore::open(root.path())?;
    let head = |id: &ResourceId, store: &LibraryStore| -> Result<Arm, Box<dyn std::error::Error>> {
        Ok(Arm::Revision(
            store
                .eval_skills_including_untested()?
                .into_iter()
                .find(|skill| &skill.resource_id == id)
                .and_then(|skill| skill.head().map(|head| head.revision_id.clone()))
                .ok_or("a head")?,
        ))
    };
    let (quiet_head, busy_head) = (head(&quiet, &store)?, head(&busy, &store)?);
    record(
        &mut store,
        &run_of(
            &quiet,
            "quiet-1",
            1_000,
            vec![arm_record(
                quiet_head,
                HarnessId::ClaudeCode,
                &[("asks", &[true])],
                false,
            )],
        ),
    )?;
    for index in 0..250 {
        record(
            &mut store,
            &run_of(
                &busy,
                &format!("busy-{index}"),
                2_000 + index,
                vec![arm_record(
                    busy_head.clone(),
                    HarnessId::ClaudeCode,
                    &[("asks", &[false])],
                    false,
                )],
            ),
        )?;
    }
    let overview = build_overview(
        &store.eval_skills()?,
        &store.eval_latest_results()?,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &engine::eval_reuse::RunContext::default(),
    );
    let card = |id: &ResourceId| {
        overview
            .skills
            .iter()
            .find(|card| &card.resource_id == id)
            .ok_or("a card")
    };
    assert!(
        card(&quiet)?.head_tested,
        "the quiet skill's only run still counts"
    );
    assert_eq!(card(&quiet)?.ran_at_ms, Some(1_005));
    assert_eq!(card(&busy)?.ran_at_ms, Some(2_000 + 249 + 5));
    Ok(())
}

#[test]
fn the_newest_arms_build_the_same_overview_as_every_run() -> Result<(), Box<dyn std::error::Error>>
{
    use engine::eval_overview::build_overview;
    use engine::eval_records::LatestEvalArm;
    use std::collections::BTreeMap;
    let root = tempdir()?;
    let (alpha, _, runs) = several_runs(root.path())?;
    let mut store = LibraryStore::open(root.path())?;
    for run in &runs {
        record(&mut store, run)?;
    }
    // A later run of Alpha's head that finished first, so finish order isn't start order.
    let mut early = run_of(
        &alpha,
        "alpha-3",
        2_001,
        vec![arm_record(
            Arm::Revision(revision_id('a')),
            HarnessId::ClaudeCode,
            &[("a-case", &[true])],
            false,
        )],
    );
    early.finished_at_ms = 2_002;
    record(&mut store, &early)?;
    let every_arm: Vec<LatestEvalArm> = store
        .eval_runs(None, 10)?
        .into_iter()
        .flat_map(|run| {
            run.arms.into_iter().map(move |arm| LatestEvalArm {
                resource_id: run.resource_id.clone(),
                run_id: run.run_id.clone(),
                started_by: run.started_by.clone(),
                started_at_ms: run.started_at_ms,
                finished_at_ms: run.finished_at_ms,
                arm,
            })
        })
        .collect();
    let results = store.eval_latest_results()?;
    let latest = &results.arms;
    let (ra, rc) = (revision_id('a'), revision_id('c'));
    let mut chosen: Vec<(bool, &str, HarnessId, i64)> = latest
        .iter()
        .map(|latest| {
            (
                latest.resource_id == alpha,
                latest.arm.arm.wire_value(),
                latest.arm.harness,
                latest.finished_at_ms,
            )
        })
        .collect();
    chosen.sort_by_key(|(alpha, arm, harness, _)| (*alpha, *arm, harness.wire_value()));
    // An older run still holds the trial numbers a newer one didn't run.
    assert_eq!(
        chosen,
        [
            (false, rc.as_str(), HarnessId::ClaudeCode, 1_505),
            (true, "no-skill", HarnessId::ClaudeCode, 1_005),
            (true, "no-skill", HarnessId::ClaudeCode, 2_005),
            (true, ra.as_str(), HarnessId::ClaudeCode, 1_005),
            (true, ra.as_str(), HarnessId::ClaudeCode, 2_005),
            (true, ra.as_str(), HarnessId::Codex, 1_005),
        ],
        "the newest to finish per (skill, delivered files, harness, case, trial number)"
    );
    // Every arm the runs hold, as skills listing every Revision the arms name.
    let mut skills = store.eval_skills()?;
    for skill in &mut skills {
        skill.versions = vec![
            engine::eval_records::EvalVersion {
                revision_id: revision_id('a'),
                number: 2,
            },
            engine::eval_records::EvalVersion {
                revision_id: revision_id('c'),
                number: 1,
            },
        ];
    }
    let read = |arms: &[LatestEvalArm]| {
        let results = engine::eval_records::LatestEvalResults {
            arms: arms.to_vec(),
            runs: results.runs.clone(),
            running: Vec::new(),
        };
        format!(
            "{:?}",
            build_overview(
                &skills,
                &results,
                &BTreeMap::new(),
                &BTreeMap::new(),
                &BTreeMap::new(),
                &engine::eval_reuse::RunContext::default(),
            )
        )
    };
    assert_eq!(read(latest), read(&every_arm));
    Ok(())
}

#[test]
fn past_the_cap_the_oldest_runs_transcripts_are_released() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Haiku", "# Haiku\n"))?;
    let resource_id = ResourceId::try_new(resource.id.clone())?;
    let mut store = LibraryStore::open(root.path())?;
    let head = Arm::Revision(revision_id('a'));
    // Each transcript is 4 bytes ("x-1\n"); different cases, so no run supersedes another.
    for (run, started, case) in [("old", 1_000, "x"), ("new", 2_000, "y")] {
        record(
            &mut store,
            &run_of(
                &resource_id,
                run,
                started,
                vec![arm_record(
                    head.clone(),
                    HarnessId::ClaudeCode,
                    &[(case, &[true, true])],
                    true,
                )],
            ),
        )?;
    }
    super::super::evals::prune_over_cap(&store.connection, 10)?;
    let kept: Vec<(String, Vec<bool>)> = store
        .eval_runs(None, 10)?
        .into_iter()
        .map(|run| {
            let kept = run.arms[0]
                .trials
                .iter()
                .map(|trial| trial.transcript == Transcript::Kept)
                .collect();
            (run.run_id.as_str().to_owned(), kept)
        })
        .collect();
    assert_eq!(
        kept,
        [
            ("new".to_owned(), vec![true, true]),
            ("old".to_owned(), vec![false, false]),
        ],
        "8 bytes fit under 10; the older run's would make 12 and 16"
    );
    Ok(())
}

#[test]
fn an_unreadable_stored_step_fails_the_read() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Haiku", "# Haiku\n"))?;
    let resource_id = ResourceId::try_new(resource.id.clone())?;
    let mut store = LibraryStore::open(root.path())?;
    record(&mut store, &run(&resource_id, "run-1", 1_000))?;
    store.connection.execute(
        "UPDATE eval_trials SET steps_json = '[{\"kind\":\"teleported\",\"text\":\"\"}]'
         WHERE trial_no = 2",
        [],
    )?;
    let read = store.eval_runs(None, 10);
    assert!(
        matches!(&read, Err(LibraryError::Invalid(message))
            if message.starts_with("stored eval steps is unreadable")),
        "{read:?}"
    );
    Ok(())
}

/// An attempt is not a version of the skill until it is published: the Evals page's versions
/// skip it, and number the published ones without gaps.
#[test]
fn eval_versions_skip_unpublished_attempts() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Haiku", "# Haiku\n"))?;
    let resource_id = ResourceId::try_new(resource.id.clone())?;
    let authoring = crate::authoring::ResourceAuthoring::default();
    let authored =
        domain::lineage::Precondition::Authored(domain::lineage::AuthoredDigest::of(&resource));
    let input = |content: &str| domain::inputs::UpdateResourceInput {
        id: resource.id.clone(),
        name: resource.name.clone(),
        description: resource.description.clone(),
        content: content.to_owned(),
        tags: resource.tags.clone(),
        invocation_policy: resource.invocation_policy,
    };
    let first_head = crate::test_support::head_revision_id(root.path(), &resource.id)?;
    authoring.save_attempt(
        root.path(),
        input("# Abandoned\n"),
        &authored,
        "agent:claude-code",
    )?;
    let kept = authoring.save_attempt(root.path(), input("# Kept\n"), &authored, "agent:codex")?;
    let mut store = LibraryStore::open(root.path())?;
    record(&mut store, &run(&resource_id, "run-1", 1_000))?;
    let versions = store.eval_skills()?.remove(0).versions;
    assert_eq!(
        versions
            .iter()
            .map(|version| (version.revision_id.clone(), version.number))
            .collect::<Vec<_>>(),
        [(first_head.clone(), 1)]
    );

    authoring.publish_attempt(root.path(), &resource_id, kept.revision_id(), &authored)?;
    let versions = LibraryStore::open(root.path())?
        .eval_skills()?
        .remove(0)
        .versions;
    assert_eq!(
        versions
            .iter()
            .map(|version| (version.revision_id.clone(), version.number))
            .collect::<Vec<_>>(),
        [(kept.revision_id().clone(), 2), (first_head, 1)]
    );
    Ok(())
}

fn spend(
    day: &str,
    actor: &str,
    run: &str,
    tokens: u64,
    usd_micros: Option<u64>,
) -> engine::eval_records::AgentEvalSpendEntry {
    engine::eval_records::AgentEvalSpendEntry {
        day: day.to_owned(),
        actor: actor.to_owned(),
        run_id: run_id(run),
        spent: engine::eval_records::AgentEvalSpend { tokens, usd_micros },
        recorded_at_ms: 1_000,
    }
}

/// A day's spend sums every agent's runs on that day only; a run recording again replaces its
/// running total instead of adding to it; clearing eval results keeps the ledger.
#[test]
fn agent_eval_spend_sums_one_day_and_survives_clearing_results()
-> Result<(), Box<dyn std::error::Error>> {
    use engine::eval_records::AgentEvalSpend;
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    assert_eq!(
        store.agent_eval_spend("2026-11-23")?,
        AgentEvalSpend::default()
    );

    store.record_agent_eval_spend(&spend(
        "2026-11-23",
        "agent:claude-code",
        "run-1",
        1_000,
        None,
    ))?;
    store.record_agent_eval_spend(&spend(
        "2026-11-23",
        "agent:claude-code",
        "run-1",
        4_000,
        Some(20_000),
    ))?;
    store.record_agent_eval_spend(&spend(
        "2026-11-23",
        "agent:codex",
        "run-2",
        500,
        Some(5_000),
    ))?;
    store.record_agent_eval_spend(&spend("2026-11-24", "agent:codex", "run-3", 9_000, None))?;

    assert_eq!(
        store.agent_eval_spend("2026-11-23")?,
        AgentEvalSpend {
            tokens: 4_500,
            usd_micros: Some(25_000)
        }
    );
    assert_eq!(
        store.agent_eval_spend("2026-11-24")?,
        AgentEvalSpend {
            tokens: 9_000,
            usd_micros: None
        }
    );
    store.clear_eval_results()?;
    assert_eq!(store.agent_eval_spend("2026-11-24")?.tokens, 9_000);
    Ok(())
}

#[test]
fn agent_eval_spend_refuses_a_bad_day_or_a_caller_that_is_not_an_agent()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    for entry in [
        spend("23/11/2026", "agent:codex", "run-1", 1, None),
        spend("2026-1-3", "agent:codex", "run-1", 1, None),
        spend("2026-11-23", "cli:terminal", "run-1", 1, None),
        spend("2026-11-23", "agent:codex", "run-1", u64::MAX, None),
    ] {
        let recorded = store.record_agent_eval_spend(&entry);
        assert!(
            matches!(recorded, Err(LibraryError::Invalid(_))),
            "{entry:?}: {recorded:?}"
        );
    }
    assert_eq!(store.agent_eval_spend("2026-11-23")?.tokens, 0);
    Ok(())
}

/// Trial stats sum each skill's measured trials per (harness, model, kind), leaving out
/// infrastructure failures, with tokens summed over the trials that reported any.
#[test]
fn trial_stats_sum_measured_trials_per_skill_harness_model_and_kind()
-> Result<(), Box<dyn std::error::Error>> {
    use engine::eval_estimate::{TrialStatsRow, TrialSums};
    let root = tempdir()?;
    let haiku = create_test_resource(root.path(), skill_input("Haiku", "# Haiku\n"))?;
    let other = create_test_resource(root.path(), skill_input("Other", "# Other\n"))?;
    let haiku = ResourceId::try_new(haiku.id.clone())?;
    let other = ResourceId::try_new(other.id.clone())?;
    let mut store = LibraryStore::open(root.path())?;
    assert_eq!(store.eval_trial_stats()?.rows, Vec::new());

    let mut first = run(&haiku, "run-1", 1_000);
    let trials = &mut first.arms[0].trials;
    trials[1].metrics.input_tokens = Some(201);
    trials[1].metrics.output_tokens = None;
    let mut broken = trials[0].clone();
    broken.trial_no = 3;
    broken.outcome = TrialOutcome::Infrastructure {
        reason: domain::eval_result::InfrastructureReason::NotLoggedIn,
    };
    broken.metrics.input_tokens = Some(1_000_000);
    trials.push(broken);
    let mut silent = trials[0].clone();
    silent.trial_no = 4;
    silent.kind = TrialKind::ShouldLoad;
    silent.metrics.input_tokens = None;
    silent.metrics.output_tokens = None;
    trials.push(silent);
    record(&mut store, &first)?;
    let mut elsewhere = run(&other, "run-2", 2_000);
    elsewhere.arms[0].trials[0].metrics.input_tokens = Some(90_000);
    record(&mut store, &elsewhere)?;

    let row = |resource_id: &ResourceId, kind, sums| TrialStatsRow {
        resource_id: resource_id.clone(),
        harness: HarnessId::ClaudeCode,
        model: "haiku".to_owned(),
        kind,
        sums,
    };
    let mut want = vec![
        row(
            &haiku,
            TrialKind::ShouldLoad,
            TrialSums {
                trials: 1,
                duration_ms: 900,
                token_trials: 0,
                tokens: 0,
            },
        ),
        row(
            &haiku,
            TrialKind::Task,
            TrialSums {
                trials: 2,
                duration_ms: 1_800,
                token_trials: 2,
                tokens: 120 + 201,
            },
        ),
        row(
            &other,
            TrialKind::Task,
            TrialSums {
                trials: 2,
                duration_ms: 1_800,
                token_trials: 2,
                tokens: 90_020 + 120,
            },
        ),
    ];
    want.sort_by(|left, right| left.resource_id.as_str().cmp(right.resource_id.as_str()));
    assert_eq!(store.eval_trial_stats()?.rows, want);
    Ok(())
}

/// What a plan reuses: one skill's newest trial per (delivered files, harness, case, trial
/// number), whichever version's arm recorded it, and nothing of another skill.
#[test]
fn stored_results_hold_the_newest_trial_of_each_cell_by_what_was_delivered()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let skill = ResourceId::try_new(
        create_test_resource(root.path(), skill_input("Quiet", "# Quiet\n"))?
            .id
            .clone(),
    )?;
    let other = ResourceId::try_new(
        create_test_resource(root.path(), skill_input("Busy", "# Busy\n"))?
            .id
            .clone(),
    )?;
    let mut store = LibraryStore::open(root.path())?;
    let same_files = delivered(&Arm::Revision(revision_id('a')));
    let arm = |revision: char, outcomes: &[bool]| {
        let mut arm = arm_record(
            Arm::Revision(revision_id(revision)),
            HarnessId::ClaudeCode,
            &[("asks", outcomes)],
            false,
        );
        arm.delivered_digest = same_files.clone();
        arm
    };
    record(
        &mut store,
        &run_of(&skill, "v1", 1_000, vec![arm('a', &[true, true, true])]),
    )?;
    // An eval-only save (v2 delivers v1's files) ran trial 1 again, later.
    record(
        &mut store,
        &run_of(&skill, "v2", 2_000, vec![arm('b', &[false])]),
    )?;
    record(
        &mut store,
        &run_of(&other, "other", 3_000, vec![arm('c', &[true])]),
    )?;

    let stored = store.eval_stored_results(&skill)?;
    let cells: Vec<(&str, &str, u32, bool)> = stored
        .iter()
        .flat_map(|latest| {
            latest.arm.trials.iter().map(|trial| {
                (
                    latest.run_id.as_str(),
                    trial.case_id.as_str(),
                    trial.trial_no,
                    trial.outcome == TrialOutcome::Pass,
                )
            })
        })
        .collect();
    assert_eq!(
        cells,
        [
            ("v1", "asks", 2, true),
            ("v1", "asks", 3, true),
            ("v2", "asks", 1, false)
        ]
    );
    assert!(stored.iter().all(|latest| latest.resource_id == skill));
    Ok(())
}

/// Recent loads count each Resource's activity in the 7 and the 30 days up to `now_ms`, both
/// ends included, and leave out a Resource with no load in the 30 days.
#[test]
fn recent_loads_count_each_resources_loads_this_week_and_this_month()
-> Result<(), Box<dyn std::error::Error>> {
    use engine::eval_overview::RecentLoads;
    use std::collections::BTreeMap;
    const DAY: i64 = 24 * 60 * 60 * 1_000;
    let root = tempdir()?;
    let haiku = create_test_resource(root.path(), skill_input("Haiku", "# Haiku\n"))?;
    let other = create_test_resource(root.path(), skill_input("Other", "# Other\n"))?;
    let old = create_test_resource(root.path(), skill_input("Old", "# Old\n"))?;
    let now = 40 * DAY;
    let mut store = LibraryStore::open(root.path())?;
    assert_eq!(store.recent_loads(now)?, BTreeMap::new());
    let events = [
        (&haiku.id, now),
        (&haiku.id, now - 7 * DAY),
        (&haiku.id, now - 7 * DAY - 1),
        (&haiku.id, now - 30 * DAY),
        (&haiku.id, now - 30 * DAY - 1),
        (&haiku.id, now + 1),
        (&other.id, now - 10 * DAY),
        (&old.id, now - 31 * DAY),
    ]
    .iter()
    .enumerate()
    .map(|(index, (resource, at))| activity_event(resource, &format!("load-{index}"), *at, None))
    .collect::<Vec<_>>();
    store.record_activity_events(&events, None)?;
    assert_eq!(
        store.recent_loads(now)?,
        BTreeMap::from([
            (
                ResourceId::try_new(haiku.id.clone())?,
                RecentLoads { week: 2, month: 4 },
            ),
            (
                ResourceId::try_new(other.id.clone())?,
                RecentLoads { week: 0, month: 1 },
            ),
        ])
    );
    Ok(())
}
