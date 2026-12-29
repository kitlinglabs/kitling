//! One trial: a temporary home and workspace, the Revision delivered, the harness run headless,
//! the result graded, and everything deleted but the bounded transcript

use std::fs;
use std::io::{self, BufRead as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use domain::eval_result::{InfrastructureReason, TrialMetrics, TrialOutcome};
use domain::eval_suite::{CaseKind, EvalCase};
use domain::identifiers::RevisionId;
use domain::resource::Resource;
use engine::canonical_bundle::CanonicalBundle;
use engine::eval_ending::{ChildEnding, classify, decided};
use engine::eval_records::EvalSpend;
use engine::eval_trial::{TrialEvent, TrialObservation, WorkspaceFile, awaits_judge, grade};
use harnesses::spec::{HeadlessAuth, HeadlessTransport, IsolatedPath, PromptPlacement};
use harnesses::trial::delivery::TrialDelivery;
use harnesses::trial::{Env, Next};

use super::environment::{TrialPaths, child_environment};
use super::helper::EvalHelper;
use super::mcp::{McpServer, ServerToolCalls};
use super::probe::HarnessSetup;
use super::process::{self, Ending, Reply, Stdin};
use super::stand_ins;

pub(crate) const MAX_TRIAL_TRANSCRIPT_BYTES: usize = 1024 * 1024;
const TRIGGER_MAX_TURNS: &str = "2";
const MAX_WORKSPACE_FILES: usize = 200;
const MAX_WORKSPACE_FILE_BYTES: u64 = 256 * 1024;

#[derive(Clone, Debug)]
pub enum ArmInput {
    Revision {
        revision_id: RevisionId,
        resource: Box<Resource>,
        bundle: CanonicalBundle,
    },
    NoSkill,
}

impl ArmInput {
    #[must_use]
    pub fn arm(&self) -> domain::eval_result::Arm {
        match self {
            Self::Revision { revision_id, .. } => {
                domain::eval_result::Arm::Revision(revision_id.clone())
            }
            Self::NoSkill => domain::eval_result::Arm::NoSkill,
        }
    }

    #[must_use]
    pub fn delivered_digest(&self) -> domain::eval_suite::DeliveredDigest {
        match self {
            Self::Revision {
                resource, bundle, ..
            } => domain::eval_suite::DeliveredDigest::of_skill(
                resource,
                bundle.files().iter().map(|file| {
                    (
                        file.relative_path.as_str(),
                        file.executable,
                        file.content.as_slice(),
                    )
                }),
            ),
            Self::NoSkill => domain::eval_suite::DeliveredDigest::nothing(),
        }
    }
}

pub(crate) struct TrialRequest<'a> {
    pub setup: &'a HarnessSetup,
    pub case: &'a EvalCase,
    pub arm: &'a ArmInput,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub timeout: Duration,
    pub budget_usd: Option<&'a str>,
    pub scratch: &'a Path,
    pub env: Env<'a>,
    pub judge: Option<&'a EvalHelper>,
    pub mcp: Option<&'a McpServer>,
}

#[derive(Clone, Debug)]
pub(crate) struct TrialRun {
    pub outcome: TrialOutcome,
    pub metrics: TrialMetrics,
    pub reported_model: Option<String>,
    pub transcript: Vec<u8>,
    pub events: Vec<TrialEvent>,
    pub server_tool_calls: Option<ServerToolCalls>,
    pub judge_spent: EvalSpend,
}

/// Why a trial couldn't be prepared or started: an infrastructure failure, never the skill's.
#[derive(Debug, thiserror::Error)]
enum TrialSetupError {
    #[error("couldn't {step} {}: {source}", path.display())]
    Io {
        step: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("the trial home has no configuration folder: {0}")]
    Configuration(#[source] harnesses::error::HarnessError),
    #[error("delivery: {0}")]
    Delivery(#[source] harnesses::error::HarnessError),
    #[error("the harness's own configuration folder wasn't found")]
    NoUserConfiguration,
    #[error("stand-ins: {0}")]
    StandIns(#[source] io::Error),
    #[error("{harness} reads a prompt that starts with - as an option; reword the test")]
    DashPrompt { harness: &'static str },
    #[error("couldn't start {}: {source}", command.display())]
    Spawn {
        command: PathBuf,
        #[source]
        source: io::Error,
    },
}

impl TrialSetupError {
    fn io(step: &'static str, path: &Path) -> impl FnOnce(io::Error) -> Self {
        let path = path.to_path_buf();
        move |source| Self::Io { step, path, source }
    }
}

impl From<TrialSetupError> for InfrastructureReason {
    fn from(error: TrialSetupError) -> Self {
        Self::Setup {
            detail: error.to_string(),
        }
    }
}

#[must_use]
pub(crate) fn run_trial(request: &TrialRequest<'_>, cancel: &AtomicBool) -> TrialRun {
    let folder = fs::create_dir_all(request.scratch)
        .and_then(|()| {
            tempfile::Builder::new()
                .prefix("trial-")
                .tempdir_in(request.scratch)
        })
        .map_err(TrialSetupError::io(
            "make a trial folder in",
            request.scratch,
        ));
    folder
        .and_then(|folder| run_in(request, folder.path(), cancel))
        .unwrap_or_else(|error| TrialRun {
            outcome: TrialOutcome::Infrastructure {
                reason: error.into(),
            },
            metrics: TrialMetrics::default(),
            reported_model: None,
            transcript: Vec::new(),
            events: Vec::new(),
            server_tool_calls: None,
            judge_spent: EvalSpend::default(),
        })
}

fn run_in(
    request: &TrialRequest<'_>,
    folder: &Path,
    cancel: &AtomicBool,
) -> Result<TrialRun, TrialSetupError> {
    let prepared = prepare(request, folder)?;
    let mut command = harness_command(request, &prepared)?;
    let started = Instant::now();
    let Output {
        finished,
        events,
        transcript,
        server_tool_calls,
    } = run_harness(request, &mut command, &prepared, cancel)?;
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let mut observation = TrialObservation {
        files: workspace_files(&prepared.workspace),
        existing: existing_files(request.case, &prepared.workspace),
        stand_in_calls: stand_ins::read_calls(&prepared.log),
        events,
        judgements: Vec::new(),
    };
    let metrics = observation.metrics(duration_ms);
    // Codex's `exec --json` events name no model; the rollout it writes in the trial home does.
    let reported_model = observation
        .events
        .iter()
        .find_map(|event| match event {
            TrialEvent::Started { model } => model.clone(),
            _ => None,
        })
        .or_else(|| match request.setup.harness {
            domain::harness::HarnessId::Codex => codex_rollout_model(&prepared.home),
            _ => None,
        });
    let ending = child_ending(&finished, request.timeout);
    let spec = &request.setup.spec;
    let phrases = engine::eval_ending::ErrorPhrases {
        login: &spec.login_errors,
        unknown_model: &spec.model_errors,
        limit: &spec.limit_errors,
    };
    let mut judge_spent = EvalSpend::default();
    let outcome = if let Some(outcome) = classify(
        &request.case.kind,
        ending,
        &finished.stderr,
        &observation,
        phrases,
    ) {
        outcome
    } else {
        // Judge last: the other graders decide first, and a judge runs only when every one of
        // them passed. A trial that already failed is never judged and costs no judge call.
        let graded = grade(request.case, &observation);
        if awaits_judge(&graded) {
            let (judged, spent) = judgements(request, &observation, cancel);
            observation.judgements = judged;
            judge_spent = spent;
            grade(request.case, &observation)
        } else {
            graded
        }
    };
    Ok(TrialRun {
        outcome,
        metrics,
        reported_model,
        transcript,
        events: observation.events,
        server_tool_calls,
        judge_spent,
    })
}

fn harness_command(
    request: &TrialRequest<'_>,
    prepared: &Prepared,
) -> Result<Command, TrialSetupError> {
    let setup = request.setup;
    let spec = setup.spec;
    let plugin = prepared
        .delivery
        .as_ref()
        .and_then(|delivery| delivery.plugin_folder.as_deref());
    let skill = prepared
        .delivery
        .as_ref()
        .map(|delivery| delivery.skill.folder.as_path());
    let arguments = harness_arguments(request, &prepared.workspace, &prepared.home, plugin, skill);

    let mut command = Command::new(&setup.command);
    command
        .args(&arguments)
        .current_dir(&prepared.workspace)
        .env_clear();
    if let (Some(config), Some(server)) = (&prepared.mcp_config, request.mcp) {
        // Headless Claude Code asks before any MCP tool and nobody can answer, so the server
        // under eval (and only it) is allowed; the sandbox and permission mode stay as they are.
        command
            .arg("--mcp-config")
            .arg(config)
            .arg("--allowedTools")
            .arg(server.allowed_tools());
    }
    let paths = TrialPaths {
        home: &prepared.home,
        configuration: &prepared.configuration,
        stand_ins: &prepared.bin,
    };
    command.envs(child_environment(
        setup.harness,
        &setup.command,
        spec,
        paths,
        request.env,
    ));
    let prompt = &request.case.prompt;
    match &spec.transport {
        HeadlessTransport::Print {
            prompt: PromptPlacement::Argument,
            ..
        } => {
            // `--` ends the options, so a prompt that starts with `-` is never read as one.
            command.arg("--").arg(prompt);
        }
        HeadlessTransport::Print {
            prompt: PromptPlacement::BareArgument,
            ..
        } => {
            if prompt.trim_start().starts_with('-') {
                return Err(TrialSetupError::DashPrompt {
                    harness: harnesses::spec::display_name(setup.harness),
                });
            }
            command.arg(prompt);
        }
        HeadlessTransport::Print {
            prompt: PromptPlacement::Stdin,
            ..
        }
        | HeadlessTransport::Acp { .. } => {}
    }
    Ok(command)
}

/// A trial's raw output, kept up to [`MAX_TRIAL_TRANSCRIPT_BYTES`]. The first line that
/// doesn't fit ends it, so what is kept has no holes, and the end says it was cut.
#[derive(Debug, Default)]
struct Transcript {
    bytes: Vec<u8>,
    full: bool,
}

impl Transcript {
    fn keep(&mut self, line: &str) {
        if self.full {
            return;
        }
        if self.bytes.len() + line.len() + 1 > MAX_TRIAL_TRANSCRIPT_BYTES {
            self.full = true;
            return;
        }
        self.bytes.extend_from_slice(line.as_bytes());
        self.bytes.push(b'\n');
    }

    fn finish(mut self, cut_lines: usize) -> Vec<u8> {
        if self.full {
            self.bytes.extend_from_slice(
                format!("[kitling] transcript truncated at {MAX_TRIAL_TRANSCRIPT_BYTES} bytes\n")
                    .as_bytes(),
            );
        }
        if cut_lines > 0 {
            self.bytes.extend_from_slice(
                format!(
                    "[kitling] {cut_lines} output lines were cut at {} bytes\n",
                    process::MAX_LINE_BYTES
                )
                .as_bytes(),
            );
        }
        self.bytes
    }
}

struct Output {
    finished: process::Finished,
    events: Vec<TrialEvent>,
    transcript: Vec<u8>,
    server_tool_calls: Option<ServerToolCalls>,
}

fn run_harness(
    request: &TrialRequest<'_>,
    command: &mut Command,
    prepared: &Prepared,
    cancel: &AtomicBool,
) -> Result<Output, TrialSetupError> {
    let spec = request.setup.spec;
    let prompt = &request.case.prompt;
    let skill = prepared
        .delivery
        .as_ref()
        .map(|delivery| delivery.skill.clone());
    let acp_model = spec
        .model_args
        .is_empty()
        .then_some(request.model)
        .flatten();
    let mut transport = harnesses::trial::transport(
        &spec.transport,
        prompt,
        &prepared.workspace,
        skill,
        acp_model,
    );
    let stdin = match &spec.transport {
        HeadlessTransport::Acp { .. } => Stdin::Conversation(transport.start()),
        HeadlessTransport::Print {
            prompt: PromptPlacement::Stdin,
            ..
        } => Stdin::Once(prompt.as_bytes()),
        HeadlessTransport::Print { .. } => Stdin::Null,
    };
    let mut events = Vec::new();
    let mut transcript = Transcript::default();
    let mut server_tool_calls = request.mcp.map(ServerToolCalls::new);
    let finished = process::run(command, stdin, request.timeout, cancel, |line| {
        if let Some(counted) = &mut server_tool_calls {
            counted.observe(line);
        }
        transcript.keep(line);
        let step = transport.on_line(line);
        // A trigger trial stops as soon as the skill loads or the first reply ends without it.
        let next = if step.next == Next::Stop || decided(&request.case.kind, &step.events) {
            Next::Stop
        } else {
            Next::Continue
        };
        events.extend(step.events);
        Reply {
            next,
            send: step.send,
        }
    })
    .map_err(|source| TrialSetupError::Spawn {
        command: request.setup.command.clone(),
        source,
    })?;
    let transcript = transcript.finish(finished.cut_lines);
    Ok(Output {
        finished,
        events,
        transcript,
        server_tool_calls,
    })
}

fn judgements(
    request: &TrialRequest<'_>,
    observation: &TrialObservation,
    cancel: &AtomicBool,
) -> (Vec<engine::eval_trial::Judgement>, EvalSpend) {
    let CaseKind::Task { graders } = &request.case.kind else {
        return (Vec::new(), EvalSpend::default());
    };
    let Some(judge) = request.judge else {
        return (Vec::new(), EvalSpend::default());
    };
    let mut spent = EvalSpend::default();
    let judged = graders
        .iter()
        .filter_map(|grader| match grader {
            domain::eval_suite::Grader::Judge { criterion } => Some(criterion),
            _ => None,
        })
        .filter_map(|criterion| {
            let verdict = super::judge::judge(
                judge,
                request.case,
                criterion,
                observation,
                request.env,
                cancel,
            )
            .inspect_err(|error| tracing::warn!(%error, "the model judge gave no verdict"))
            .ok()?;
            spent += verdict.1;
            Some(engine::eval_trial::Judgement {
                criterion: criterion.clone(),
                verdict: verdict.0,
            })
        })
        .collect();
    (judged, spent)
}

struct Prepared {
    home: PathBuf,
    workspace: PathBuf,
    bin: PathBuf,
    configuration: PathBuf,
    delivery: Option<TrialDelivery>,
    log: PathBuf,
    mcp_config: Option<PathBuf>,
}

fn prepare(request: &TrialRequest<'_>, folder: &Path) -> Result<Prepared, TrialSetupError> {
    let setup = request.setup;
    let home = folder.join("home");
    let workspace = folder.join("workspace");
    let bin = folder.join("bin");
    for path in [&home, &workspace] {
        fs::create_dir_all(path).map_err(TrialSetupError::io("make", path))?;
    }
    for fixture in &request.case.fixtures {
        let path = workspace.join(fixture.path.as_str());
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(TrialSetupError::io("make", parent))?;
        }
        fs::write(&path, &fixture.content).map_err(TrialSetupError::io("write", &path))?;
    }
    let configuration = harnesses::trial::delivery::configuration_root(&home, setup.harness)
        .map_err(TrialSetupError::Configuration)?;
    fs::create_dir_all(&configuration).map_err(TrialSetupError::io("make", &configuration))?;

    let delivery = match request.arm {
        ArmInput::Revision {
            resource, bundle, ..
        } => Some(
            harnesses::trial::delivery::deliver_skill(&home, setup.harness, resource, bundle)
                .map_err(TrialSetupError::Delivery)?,
        ),
        ArmInput::NoSkill => None,
    };

    if let HeadlessAuth::LinkFile { files } = &setup.spec.auth {
        let source = setup
            .user_configuration
            .as_deref()
            .ok_or(TrialSetupError::NoUserConfiguration)?;
        for file in files {
            let from = source.join(file);
            if from.exists() {
                let to = configuration.join(file);
                std::os::unix::fs::symlink(&from, &to).map_err(TrialSetupError::io("link", &to))?;
            }
        }
    }

    let log = folder.join(stand_ins::LOG_FILE);
    stand_ins::install(&request.case.stand_ins, &bin, &folder.join("replies"), &log)
        .map_err(TrialSetupError::StandIns)?;
    if setup.spec.isolate_env.get("HOME") == Some(&IsolatedPath::Home) {
        stand_ins::lead_login_shells(&home, &bin).map_err(TrialSetupError::StandIns)?;
    }

    let mcp_config = match request.mcp {
        Some(server) => {
            let path = folder.join("mcp.json");
            fs::write(&path, server.config().to_string())
                .map_err(TrialSetupError::io("write", &path))?;
            Some(path)
        }
        None => None,
    };

    Ok(Prepared {
        home,
        workspace,
        bin,
        configuration,
        delivery,
        log,
        mcp_config,
    })
}

pub(super) fn harness_arguments(
    request: &TrialRequest<'_>,
    workspace: &Path,
    home: &Path,
    plugin: Option<&Path>,
    skill: Option<&Path>,
) -> Vec<String> {
    let workspace_text = workspace.to_string_lossy().into_owned();
    let home_text = home.to_string_lossy().into_owned();
    let plugin_text = plugin.map(|folder| folder.to_string_lossy().into_owned());
    let skill_text = skill.map(|folder| folder.to_string_lossy().into_owned());
    request.setup.spec.trial_arguments(&|name| match name {
        "workspace" => Some(workspace_text.as_str()),
        "home" => Some(home_text.as_str()),
        "model" => request.model,
        "effort" => request.effort,
        "plugin" => plugin_text.as_deref(),
        "skill" => skill_text.as_deref(),
        "budget_usd" => request.budget_usd,
        "max_turns" => request
            .case
            .trigger()
            .is_some()
            .then_some(TRIGGER_MAX_TURNS),
        _ => None,
    })
}

fn codex_rollout_model(home: &Path) -> Option<String> {
    let sessions =
        harnesses::trial::delivery::configuration_root(home, domain::harness::HarnessId::Codex)
            .ok()?
            .join("sessions");
    let mut folders = vec![sessions];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                folders.push(path);
                continue;
            }
            if path
                .extension()
                .is_none_or(|extension| extension != "jsonl")
            {
                continue;
            }
            let Ok(rollout) = fs::File::open(&path) else {
                continue;
            };
            // The model is near the start; the rest can be the whole session.
            let lines = io::BufReader::new(rollout).lines();
            let model = lines.map_while(Result::ok).find_map(|line| {
                let record: serde_json::Value = serde_json::from_str(&line).ok()?;
                (record.get("type")?.as_str()? == "turn_context")
                    .then(|| {
                        record
                            .get("payload")?
                            .get("model")?
                            .as_str()
                            .map(str::to_owned)
                    })
                    .flatten()
            });
            if model.is_some() {
                return model;
            }
        }
    }
    None
}

fn child_ending(finished: &process::Finished, timeout: Duration) -> ChildEnding {
    match finished.ending {
        Ending::Exited => ChildEnding::Exited {
            exit_code: finished.status.and_then(|status| status.code()),
        },
        Ending::StoppedEarly => ChildEnding::StoppedEarly,
        Ending::TimedOut => ChildEnding::TimedOut {
            seconds: timeout.as_secs(),
        },
        Ending::Cancelled => ChildEnding::Cancelled,
    }
}

fn existing_files(case: &domain::eval_suite::EvalCase, workspace: &Path) -> Vec<String> {
    let CaseKind::Task { graders } = &case.kind else {
        return Vec::new();
    };
    graders
        .iter()
        .filter_map(|grader| match grader {
            domain::eval_suite::Grader::FileExists { path } => Some(path.as_str()),
            _ => None,
        })
        .filter(|path| {
            fs::symlink_metadata(workspace.join(path)).is_ok_and(|metadata| metadata.is_file())
        })
        .map(str::to_owned)
        .collect()
}

fn workspace_files(workspace: &Path) -> Vec<WorkspaceFile> {
    let mut files = Vec::new();
    let mut folders = vec![workspace.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            if files.len() >= MAX_WORKSPACE_FILES {
                return files;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                let name = entry.file_name();
                if name != ".git" && name != "node_modules" {
                    folders.push(path);
                }
            } else if kind.is_file()
                && entry
                    .metadata()
                    .is_ok_and(|metadata| metadata.len() <= MAX_WORKSPACE_FILE_BYTES)
                && let Ok(text) = fs::read_to_string(&path)
                && let Ok(relative) = path.strip_prefix(workspace)
            {
                files.push(WorkspaceFile {
                    path: relative.to_string_lossy().into_owned(),
                    text,
                });
            }
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transcript_stops_at_the_first_line_past_the_cap_and_says_so() {
        let mut transcript = Transcript::default();
        let half = "x".repeat(MAX_TRIAL_TRANSCRIPT_BYTES / 2);
        transcript.keep("first");
        transcript.keep(&half);
        transcript.keep(&half);
        transcript.keep("small, but after a hole");
        let bytes = transcript.finish(2);
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.starts_with(&format!(
            "first
{half}
[kitling] transcript truncated"
        )));
        assert!(
            !text.contains("after a hole"),
            "nothing after the cut is kept"
        );
        assert!(text.ends_with(
            "[kitling] 2 output lines were cut at 4194304 bytes
"
        ));
        assert_eq!(Transcript::default().finish(0), b"");
    }

    #[test]
    fn a_codex_trial_ran_on_the_model_its_rollout_names() -> Result<(), Box<dyn std::error::Error>>
    {
        let home = tempfile::TempDir::new()?;
        assert_eq!(codex_rollout_model(home.path()), None, "no rollout yet");
        let day = home.path().join(".codex/sessions/2026/11/28");
        fs::create_dir_all(&day)?;
        fs::write(
            day.join("rollout-2026-11-28T10-00-00-abc.jsonl"),
            concat!(
                r#"{"type":"session_meta","payload":{"id":"abc"}}"#,
                "\n",
                r#"{"type":"turn_context","payload":{"model":"gpt-5.1-codex"}}"#,
                "\n",
            ),
        )?;
        assert_eq!(
            codex_rollout_model(home.path()),
            Some("gpt-5.1-codex".to_owned())
        );
        Ok(())
    }

    #[test]
    fn a_setup_error_is_a_setup_infrastructure_reason() {
        let error = TrialSetupError::io("write", Path::new("/trial/x"))(io::Error::other("full"));
        assert_eq!(
            InfrastructureReason::from(error),
            InfrastructureReason::Setup {
                detail: "couldn't write /trial/x: full".to_owned()
            }
        );
    }
}
