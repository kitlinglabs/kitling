//! One trial's sandbox: a temporary HOME and a Library seeded from the suite, the `kitling mcp`
//! server that serves them, and the in-process host that seeds them and reads them back.
//!
//! Nothing here resolves the process HOME. The host is given the sandbox HOME's harness
//! folders, a fixed agent write policy, and a git cache inside the Library; the server gets
//! every variable that locates user state pointed into the sandbox (as `tests/support` does),
//! so its writes land in the sandbox's harness folders, never the user's.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use domain::discovery::DiscoveryStatus;
use engine::commands::{CommandResult, LibraryCommand};
use engine::library_runtime::SourceRefreshRequest;
use engine::mutations::LibraryMutation;
use engine::operation::Actor;
use eval_runner::mcp::McpServer;
use harnesses::configuration::HarnessConfiguration;
use harnesses::inventory::{HarnessEnvironment, detect_commands};
use protocol::request::{Request, RequestEnvelope};
use protocol::response::Response;
use runtime::host::{Host, LaneDriver};
use runtime::library::LibraryRuntime;
use runtime::owner::{OwnedLibrary, RuntimeOwner};
use runtime::preferences::AgentWritePolicy;
use serde_json::Value;

use super::suite::{HOME_PLACEHOLDER, Seed, SeedStep, SeedUninstall};

pub const SERVER_NAME: &str = "kitling";

#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("couldn't make a sandbox in {}: {source}", scratch.display())]
    Create {
        scratch: PathBuf,
        source: std::io::Error,
    },
    #[error(transparent)]
    Own(#[from] runtime::owner::OpenLibraryError),
    #[error(transparent)]
    Open(#[from] runtime::errors::SupervisorError),
    #[error(transparent)]
    Generation(#[from] engine::errors::CoordinatorStateError),
    #[error(transparent)]
    Preferences(#[from] runtime::preferences::PreferenceError),
    #[error(transparent)]
    Actor(#[from] engine::operation::ActorError),
    #[error("{0}")]
    Command(String),
    #[error("observing the harness folders returned another result")]
    UnexpectedResult,
    #[error("adopt: the harness folders hold nothing new")]
    NothingToAdopt,
    #[error("uninstall: {selector} isn't installed for {harness}")]
    NotInstalled { selector: String, harness: String },
    #[error("{op}: {message}")]
    BadFrame { op: String, message: String },
    #[error("{op}: {code:?}: {message}")]
    Refused {
        op: String,
        code: protocol::response::ErrorCode,
        message: String,
    },
    #[error("{op} failed without an error")]
    FailedSilently { op: String },
    #[error("couldn't {action} {}: {source}", path.display())]
    Io {
        action: &'static str,
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("seed step {number}: {source}")]
    Step { number: usize, source: Box<Self> },
}

pub struct Sandbox {
    root: tempfile::TempDir,
}

impl Sandbox {
    pub fn new(scratch: &Path) -> Result<Self, SandboxError> {
        let made = std::fs::create_dir_all(scratch)
            .and_then(|()| {
                tempfile::Builder::new()
                    .prefix("mcp-sandbox-")
                    .tempdir_in(scratch)
            })
            .and_then(|root| {
                std::fs::create_dir_all(root.path().join("home"))?;
                std::fs::create_dir_all(root.path().join("library"))?;
                Ok(root)
            });
        made.map(|root| Self { root })
            .map_err(|source| SandboxError::Create {
                scratch: scratch.to_path_buf(),
                source,
            })
    }

    #[must_use]
    pub fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    #[must_use]
    pub fn library(&self) -> PathBuf {
        self.root.path().join("library")
    }

    /// `kitling mcp` (the binary at `kitling`) serving this sandbox's Library, with HOME, the
    /// harness home, the config home and the socket all inside the sandbox. It runs in process,
    /// never through an app: an app would deliver into its own HOME.
    #[must_use]
    pub fn server(&self, kitling: &Path) -> McpServer {
        let home = self.home().display().to_string();
        McpServer {
            name: SERVER_NAME.to_owned(),
            command: kitling.to_path_buf(),
            args: vec![
                "--library".to_owned(),
                self.library().display().to_string(),
                "mcp".to_owned(),
            ],
            env: BTreeMap::from([
                ("HOME".to_owned(), home.clone()),
                ("KITLING_HARNESS_HOME".to_owned(), home),
                (
                    "XDG_CONFIG_HOME".to_owned(),
                    self.home().join(".config").display().to_string(),
                ),
                (
                    runtime::ipc::SOCKET_ENV.to_owned(),
                    self.root
                        .path()
                        .join("run")
                        .join("kitling.sock")
                        .display()
                        .to_string(),
                ),
            ]),
        }
    }

    pub fn open(&self) -> Result<SandboxLibrary, SandboxError> {
        let library = self.library();
        let OwnedLibrary { location, owner } = RuntimeOwner::open(&library)?;
        // The person confirmed Setup with the harnesses the seed made: the same choice the
        // server in this HOME reads from its saved preference.
        let runtime = LibraryRuntime::open(
            location,
            confirm_setup(&self.home())?,
            HarnessEnvironment::for_home(self.home()),
        )?;
        let git =
            runtime::git::sources::GitSources::new(Some(runtime::git::cache_directory(&library)));
        let host = Host::new(Arc::new(runtime.with_owner(owner)), LaneDriver::Inline)
            .with_policy(|| AgentWritePolicy::On)
            .with_git_sources(Arc::new(git));
        let actor = Actor::cli("mcp-eval")?;
        Ok(SandboxLibrary { host, actor })
    }
}

pub struct SandboxLibrary {
    host: Host,
    actor: Actor,
}

impl SandboxLibrary {
    #[must_use]
    pub fn send(&self, request: Request) -> Response {
        self.host
            .handle_as(RequestEnvelope::new(request), &self.actor)
    }

    pub fn data(&self, request: Request) -> Result<Value, SandboxError> {
        let op = op_name(&request);
        ok_data(&op, self.send(request))
    }

    fn adopt(&self) -> Result<(), SandboxError> {
        let runtime = self.host.runtime();
        runtime.request_plugin_observation();
        runtime.run_until_idle();
        let generation = || runtime.coordinator().current_generation();
        let observed = runtime
            .execute(LibraryCommand::ObserveSources {
                generation: generation()?,
                request: SourceRefreshRequest::full_scan(),
            })
            .map_err(|failure| SandboxError::Command(failure.detail))?;
        let CommandResult::SourceRefresh { result, .. } = observed else {
            return Err(SandboxError::UnexpectedResult);
        };
        let candidates: Vec<_> = result
            .candidates
            .into_iter()
            .map(|candidate| candidate.candidate)
            .filter(|candidate| candidate.item.status != DiscoveryStatus::Adopted)
            .collect();
        if candidates.is_empty() {
            return Err(SandboxError::NothingToAdopt);
        }
        runtime
            .execute(LibraryCommand::Mutate {
                generation: generation()?,
                mutation: LibraryMutation::AdoptNativeResources {
                    candidates: candidates.into_boxed_slice(),
                },
            })
            .map(drop)
            .map_err(|failure| SandboxError::Command(failure.detail))
    }
}

impl SandboxLibrary {
    fn uninstall(&self, removal: &SeedUninstall) -> Result<(), SandboxError> {
        let plan = self.data(Request::ResourceDeliveryRemovePreview {
            kind: removal.kind,
            selector: removal.selector.clone(),
            if_match: None,
        })?;
        let artifact = plan
            .get("artifacts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|artifact| {
                artifact
                    .get("harnesses")
                    .and_then(Value::as_array)
                    .is_some_and(|harnesses| {
                        harnesses
                            .iter()
                            .any(|harness| harness.as_str() == Some(removal.harness.as_str()))
                    })
            })
            .and_then(|artifact| artifact.get("artifact_id").and_then(Value::as_str))
            .ok_or_else(|| SandboxError::NotInstalled {
                selector: removal.selector.clone(),
                harness: removal.harness.clone(),
            })?;
        self.data(Request::ResourceDeliveryRemove {
            kind: removal.kind,
            selector: removal.selector.clone(),
            artifact_id: Some(artifact.to_owned()),
            if_match: None,
        })
        .map(drop)
    }
}

impl Drop for SandboxLibrary {
    fn drop(&mut self) {
        self.host.close();
    }
}

fn op_name(request: &Request) -> String {
    serde_json::to_value(request)
        .ok()
        .and_then(|value| value.get("op").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| "request".to_owned())
}

fn ok_data(op: &str, response: Response) -> Result<Value, SandboxError> {
    match (response.ok, response.data, response.error) {
        (true, data, _) => Ok(data.unwrap_or(Value::Null)),
        (false, _, Some(error)) => Err(SandboxError::Refused {
            op: op.to_owned(),
            code: error.code,
            message: error.message,
        }),
        (false, _, None) => Err(SandboxError::FailedSilently { op: op.to_owned() }),
    }
}

pub fn seed(sandbox: &Sandbox, seed: &Seed) -> Result<(), SandboxError> {
    for (number, step) in seed.steps.iter().enumerate() {
        run_step(sandbox, step).map_err(|error| SandboxError::Step {
            number: number + 1,
            source: Box::new(error),
        })?;
    }
    Ok(())
}

fn run_step(sandbox: &Sandbox, step: &SeedStep) -> Result<(), SandboxError> {
    let io = |action, path: &Path| {
        let path = path.to_path_buf();
        move |source| SandboxError::Io {
            action,
            path,
            source,
        }
    };
    let home = sandbox.home();
    for folder in &step.folders {
        let path = home.join(folder);
        std::fs::create_dir_all(&path).map_err(io("make", &path))?;
    }
    for (file, content) in &step.files {
        let path = home.join(file);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(io("make", parent))?;
        }
        std::fs::write(&path, content).map_err(io("write", &path))?;
    }
    install_harness_stubs_for_home(&home)?;
    confirm_setup(&home)?;
    if !step.adopt && step.requests.is_empty() && step.uninstall.is_empty() {
        return Ok(());
    }
    let library = sandbox.open()?;
    if step.adopt {
        library.adopt()?;
    }
    let home_text = home.display().to_string();
    for frame in &step.requests {
        let frame = with_home(frame.clone(), &home_text);
        let op = frame
            .get("op")
            .and_then(Value::as_str)
            .unwrap_or("request")
            .to_owned();
        let mut envelope = frame;
        if let Value::Object(fields) = &mut envelope {
            fields
                .entry("schema")
                .or_insert_with(|| Value::String(protocol::SCHEMA.to_owned()));
        }
        let envelope =
            RequestEnvelope::from_frame(envelope).map_err(|error| SandboxError::BadFrame {
                op: op.clone(),
                message: error.message,
            })?;
        ok_data(&op, library.host.handle_as(envelope, &library.actor))?;
    }
    for removal in &step.uninstall {
        library.uninstall(removal)?;
    }
    Ok(())
}

/// Saves under `home` a Setup the person confirmed, choosing what Setup suggests for the
/// harnesses installed there, so the `kitling mcp` server in this HOME delivers to them; returns
/// that configuration for the in-process host.
fn confirm_setup(home: &Path) -> Result<HarnessConfiguration, SandboxError> {
    let environment = HarnessEnvironment::for_home(home);
    let chosen = domain::harness::HarnessId::BUILT_IN
        .into_iter()
        .filter(|&harness| {
            engine::harness_catalog::suggested_for_setup(harness, environment.is_installed(harness))
        });
    let mut preferences = runtime::preferences::SetupPreferences::default();
    preferences.mark_completed();
    preferences.set_harness_configuration(true, engine::harness_catalog::harnesses_to_mask(chosen));
    runtime::preferences::save_in(home, preferences)?;
    Ok(preferences.harness_configuration())
}

/// Stubs the `[detect]` commands of every harness whose primary config folder the seed made,
/// so strict install detection counts it installed.
fn install_harness_stubs_for_home(home: &Path) -> Result<(), SandboxError> {
    let io = |action, path: &Path| {
        let path = path.to_path_buf();
        move |source| SandboxError::Io {
            action,
            path,
            source,
        }
    };
    let bin = home.join(".local/bin");
    for (configuration, commands) in detect_commands(&HarnessEnvironment::for_home(home)) {
        if !configuration.is_dir() {
            continue;
        }
        std::fs::create_dir_all(&bin).map_err(io("make", &bin))?;
        for command in commands {
            let stub = bin.join(command);
            std::fs::write(&stub, "#!/bin/sh\n").map_err(io("write", &stub))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))
                    .map_err(io("chmod", &stub))?;
            }
        }
    }
    Ok(())
}

fn with_home(value: Value, home: &str) -> Value {
    match value {
        Value::String(text) => Value::String(text.replace(HOME_PLACEHOLDER, home)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| with_home(item, home))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, item)| (key, with_home(item, home)))
                .collect(),
        ),
        other => other,
    }
}
