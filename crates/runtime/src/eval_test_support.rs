//! The eval fixture shared by the eval service and host eval tests: a Library holding the
//! haiku-writer skill and its suite, and stand-in `claude` scripts.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};
use domain::inputs::CreateResourceInput;
use domain::resource::{InvocationPolicy, ResourceKind};
use engine::commands::{CommandResult, LibraryCommand};
use engine::mutations::{LibraryMutation, MutationOutcome};
use eval_runner::probe::HarnessSetup;
use harnesses::configuration::HarnessConfiguration;
use tempfile::TempDir;

use crate::library::LibraryRuntime;
use crate::preferences::eval_setup::{EvalModel, EvalSetup};
use crate::test_support::{TestResult, test_library};

pub const INIT: &str = r#"{"type":"system","subtype":"init","model":"claude-haiku-4-5"}"#;
pub const RESULT: &str = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","usage":{"input_tokens":10,"output_tokens":5}}"#;
pub const LOAD: &str = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Skill","input":{"skill":"kitling:haiku-writer"}}]}}"#;

/// The grader every fixture case carries: the skill was loaded.
const LOADS: &[u8] = b"---\ntype: tool_used\ntool: Skill\n---\n";

pub struct Fixture {
    pub folder: TempDir,
    pub runtime: Arc<LibraryRuntime>,
    pub resource_id: ResourceId,
    /// The skill's revision before its suite was saved.
    pub first: RevisionId,
    /// The skill's head: the suite's revision, or `first` when there are no cases.
    pub head: RevisionId,
}

pub fn execute(runtime: &LibraryRuntime, command: LibraryCommand) -> TestResult<CommandResult> {
    Ok(runtime.execute(command).map_err(|failure| failure.detail)?)
}

pub fn generation(runtime: &LibraryRuntime) -> TestResult<engine::ids::Generation> {
    Ok(runtime.coordinator().current_generation()?)
}

/// A Library holding the haiku-writer skill with one eval case per `(case, prompt)`, each graded
/// by [`LOADS`].
pub fn library(cases: &[(&str, &str)]) -> TestResult<Fixture> {
    // Claude Code turned on: evals run only in a harness that is.
    let (test_library, runtime) = test_library(
        HarnessConfiguration::new(true, [domain::harness::HarnessId::ClaudeCode]),
        &[],
    )?;
    let runtime = Arc::new(runtime);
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
    let mut head = first.clone();
    if !cases.is_empty() {
        let mut files = Vec::new();
        for (case, prompt) in cases {
            files.push((
                format!("evals/{case}/prompt.md"),
                prompt.as_bytes().to_vec(),
            ));
            files.push((format!("evals/{case}/graders/loads.md"), LOADS.to_vec()));
        }
        head = save_suite(&runtime, &resource_id, files, &head)?;
    }
    Ok(Fixture {
        folder: test_library.folder,
        runtime,
        resource_id,
        first,
        head,
    })
}

pub fn save_suite(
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

pub fn fake_claude(folder: &Path, body: &str) -> TestResult<HarnessSetup> {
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

/// A script body printing each of `lines`.
pub fn printing(lines: &[&str]) -> String {
    lines
        .iter()
        .map(|line| format!("printf '%s\\n' '{line}'"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A named pipe in `folder` a stand-in blocks on until the test opens it.
pub fn pipe(folder: &Path) -> TestResult<PathBuf> {
    let path = folder.join("started");
    let made = std::process::Command::new("mkfifo").arg(&path).status()?;
    if !made.success() {
        return Err("mkfifo failed".into());
    }
    Ok(path)
}

pub fn model(value: &str) -> EvalModel {
    EvalModel::new(value).unwrap_or_else(|error| panic!("{error}"))
}

pub fn eval_setup() -> EvalSetup {
    EvalSetup::new(
        BTreeMap::from([(HarnessId::ClaudeCode, model("sonnet"))]),
        model("opus"),
    )
    .unwrap_or_else(|error| panic!("{error}"))
}
