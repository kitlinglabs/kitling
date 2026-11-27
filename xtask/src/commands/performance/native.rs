//! The native-startup scenario: an xctrace Time Profiler recording of an explicit app target.

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Child, Command as ProcessCommand, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use rustix::process::{Pid, Signal, kill_process};

use super::{
    RunOptions,
    artifact::{
        APP_LEDGER_SCHEMA_VERSION, AppMilestone, EventName, EventStatus, Metric,
        PerformanceArtifact, elapsed_nanos, emit_artifact, is_safe_field, new_artifact, now,
    },
    fixture::FixtureValidation,
    preflight::{NATIVE_TEMPLATE, native_preflight, resolve_app_launch_target},
};
use crate::{
    commands::{EXIT_INVALID_ARTIFACT, EXIT_RUNTIME, EXIT_TOOL_UNAVAILABLE, EXIT_USAGE, failure},
    support::{fs::copy_tree, provenance::digest_file},
};

const NATIVE_RECORD_GRACE_MS: u64 = 30_000;
/// How long an interrupted xctrace gets to finalize its trace before the runner kills it.
const NATIVE_INTERRUPT_GRACE: Duration = Duration::from_secs(15);
/// How long the launched app gets to exit on SIGTERM before the runner kills it.
const NATIVE_APP_TERMINATE_GRACE: Duration = Duration::from_secs(5);
/// How long a killed app gets to leave the process list.
const NATIVE_APP_KILL_GRACE: Duration = Duration::from_secs(1);
const NATIVE_APP_POLL: Duration = Duration::from_millis(50);
const NATIVE_RECORD_POLL: Duration = Duration::from_millis(25);
const NATIVE_TRACE_FILE: &str = "time-profiler.trace";
const APP_LEDGER_FILE: &str = "app-performance.jsonl";
const MAX_APP_LEDGER_BYTES: u64 = 1024 * 1024;
const NATIVE_RECORD_TIME_LIMIT_EXIT_CODE: i32 = 54;
const NATIVE_TRACE_SAMPLE_POLICY: &str = "xctrace success or expected time-limit completion; the trace carries no app milestones and JSON milestone extraction is unavailable";
pub(super) const ERROR_REQUIRED_TOOL_UNAVAILABLE: &str = "required_tool_unavailable";
pub(super) const ERROR_NATIVE_APP_TARGET_INVALID: &str = "native_app_target_invalid";
pub(super) const ERROR_NATIVE_APP_NOT_RUNNABLE: &str = "native_app_not_runnable";
pub(super) const ERROR_NATIVE_TEMPLATE_UNAVAILABLE: &str = "native_template_unavailable";
pub(super) const ERROR_NATIVE_DEVICE_UNAVAILABLE: &str = "native_device_unavailable";
pub(super) const ERROR_NATIVE_RECORD_TIMEOUT: &str = "native_record_timeout";
pub(super) const ERROR_NATIVE_RECORD_CANCELLED: &str = "native_record_cancelled";
pub(super) const ERROR_NATIVE_RECORD_FAILED: &str = "native_record_failed";
pub(super) const ERROR_NATIVE_TRACE_MISSING: &str = "native_trace_missing";
pub(super) const ERROR_NATIVE_TERMINAL_MILESTONE_MISSING: &str =
    "native_terminal_milestone_missing";
const NATIVE_TERMINAL_MILESTONE: &str = "after_content_frame";

pub(super) fn run_native_startup(
    options: &RunOptions,
    validation: &FixtureValidation,
) -> Result<()> {
    let run_started = Instant::now();
    let mut artifact = new_artifact(options, validation)?;
    artifact.push_event(EventName::ScenarioStarted, EventStatus::Started, Some(0));
    let preflight = native_preflight(options.app.as_deref(), options.duration_ms);
    let preflight_status = if preflight.xctrace_available {
        EventStatus::Completed
    } else {
        EventStatus::Unavailable
    };
    artifact.preflight = Some(preflight);
    artifact.push_event(
        EventName::NativePreflightCompleted,
        preflight_status,
        Some(elapsed_nanos(run_started)),
    );
    let app = match native_target(&artifact, options) {
        Ok(app) => app,
        Err(native_failure) => {
            return finish_native_failure(&mut artifact, options, native_failure, run_started);
        }
    };
    artifact.provenance.binary_digest = digest_file(&app)?;
    // The profiled app gets a runner-owned copy, so it cannot change the validated fixture.
    let native_fixture = tempfile::tempdir().context("could not create native fixture root")?;
    copy_tree(&options.fixture, native_fixture.path())?;
    let native_options = RunOptions {
        fixture: native_fixture.path().to_path_buf(),
        ..options.clone()
    };
    // `record_native_trace` stops the app it launched before returning, so the fixture copy
    // the app reads outlives it.
    let outcome = record_native_trace(&mut artifact, &native_options, &app, run_started);
    drop(native_fixture);
    match outcome? {
        None => emit_artifact(&options.output, &artifact, options.json),
        Some(native_failure) => {
            finish_native_failure(&mut artifact, options, native_failure, run_started)
        }
    }
}

fn native_target(
    artifact: &PerformanceArtifact,
    options: &RunOptions,
) -> std::result::Result<PathBuf, NativeFailure> {
    let Some(app) = options.app.as_deref() else {
        return Err(NativeFailure {
            category: ERROR_NATIVE_APP_TARGET_INVALID,
            status: "invalid",
            event_status: EventStatus::Failed,
            event_name: EventName::ScenarioFailed,
            message: "native-startup requires an explicit app target",
        });
    };
    let Some(preflight) = artifact.preflight.as_ref() else {
        return Err(NativeFailure {
            category: "artifact_validation",
            status: "invalid",
            event_status: EventStatus::Failed,
            event_name: EventName::ScenarioFailed,
            message: "native preflight was not recorded",
        });
    };
    let failure = if !preflight.app_present {
        Some(NativeFailure {
            category: ERROR_NATIVE_APP_TARGET_INVALID,
            status: "invalid",
            event_status: EventStatus::Failed,
            event_name: EventName::ScenarioFailed,
            message: "native app target does not exist",
        })
    } else if !preflight.app_runnable {
        Some(NativeFailure {
            category: ERROR_NATIVE_APP_NOT_RUNNABLE,
            status: "invalid",
            event_status: EventStatus::Failed,
            event_name: EventName::ScenarioFailed,
            message: "native app target is not runnable",
        })
    } else if !preflight.xctrace_available {
        Some(NativeFailure {
            category: ERROR_REQUIRED_TOOL_UNAVAILABLE,
            status: "tool_unavailable",
            event_status: EventStatus::Unavailable,
            event_name: EventName::ScenarioFailed,
            message: "xctrace is unavailable",
        })
    } else {
        None
    };
    if let Some(failure) = failure {
        return Err(failure);
    }
    resolve_app_launch_target(app).ok_or(NativeFailure {
        category: ERROR_NATIVE_APP_NOT_RUNNABLE,
        status: "invalid",
        event_status: EventStatus::Failed,
        event_name: EventName::ScenarioFailed,
        message: "native app target is not runnable",
    })
}

/// Records the trace and imports the app ledger; returns why the run failed, if it did.
fn record_native_trace(
    artifact: &mut PerformanceArtifact,
    options: &RunOptions,
    app: &Path,
    run_started: Instant,
) -> Result<Option<NativeFailure>> {
    let trace = options.output.join(NATIVE_TRACE_FILE);
    for name in [EventName::ProcessLaunch, EventName::NativeRecordStarted] {
        artifact.push_event(name, EventStatus::Started, Some(elapsed_nanos(run_started)));
    }
    // Stops the app xctrace launched however this returns, before the caller deletes the
    // fixture copy the app reads.
    let mut launched = LaunchedApp::new(
        &options.output.join(APP_LEDGER_FILE),
        NATIVE_APP_TERMINATE_GRACE,
    );
    let record = run_native_process(options, app, &trace)?;
    let termination = launched.terminate();
    artifact.push_event(
        EventName::NativeAppTerminated,
        termination.event_status(),
        Some(elapsed_nanos(run_started)),
    );
    artifact.finished_at = now();
    import_app_ledger(artifact, &options.output.join(APP_LEDGER_FILE), run_started);
    if let Some(preflight) = artifact.preflight.as_mut() {
        preflight.record_exit_code = match &record.end {
            RecordEnd::Exited(status) => status.code(),
            RecordEnd::TimedOut => None,
        };
        preflight.record_timed_out = matches!(record.end, RecordEnd::TimedOut);
    }
    let terminal_milestone_seen = record.terminal_milestone_seen
        || artifact
            .app_milestones
            .iter()
            .any(|milestone| milestone.name == NATIVE_TERMINAL_MILESTONE);
    if let Some(native_failure) =
        native_record_failure(&record.end, terminal_milestone_seen, &trace)
    {
        return Ok(Some(native_failure));
    }
    artifact.artifacts.push(NATIVE_TRACE_FILE.to_owned());
    artifact.metrics.push(Metric {
        name: "native_trace_recorded".to_owned(),
        unit: "boolean".to_owned(),
        samples: 1,
        minimum: 1,
        median: 1,
        p95: 1,
        maximum: 1,
        sample_policy: NATIVE_TRACE_SAMPLE_POLICY.to_owned(),
    });
    for name in [
        EventName::NativeRecordCompleted,
        EventName::ScenarioCompleted,
    ] {
        artifact.push_event(
            name,
            EventStatus::Completed,
            Some(elapsed_nanos(run_started)),
        );
    }
    Ok(None)
}

/// Adds the app's milestone ledger to the artifact, or an event saying why there is none.
fn import_app_ledger(artifact: &mut PerformanceArtifact, ledger: &Path, run_started: Instant) {
    let status = match read_app_ledger(ledger) {
        Ok(Some(milestones)) => {
            if let Some(preflight) = artifact.preflight.as_mut() {
                preflight.app_milestones_available = !milestones.is_empty();
            }
            artifact.app_milestones = milestones;
            artifact.artifacts.push(APP_LEDGER_FILE.to_owned());
            return;
        }
        Ok(None) => EventStatus::Unavailable,
        Err(_) => EventStatus::Failed,
    };
    artifact.push_event(
        EventName::NativeSignpostExtractionUnavailable,
        status,
        Some(elapsed_nanos(run_started)),
    );
}

/// Why a finished xctrace recording is not a usable result, or `None` when it is.
fn native_record_failure(
    end: &RecordEnd,
    terminal_milestone_seen: bool,
    trace: &Path,
) -> Option<NativeFailure> {
    let (category, event_status, message) = match end {
        RecordEnd::TimedOut => (
            ERROR_NATIVE_RECORD_TIMEOUT,
            EventStatus::TimedOut,
            "xctrace exceeded the bounded record timeout",
        ),
        RecordEnd::Exited(_) if !terminal_milestone_seen => (
            ERROR_NATIVE_TERMINAL_MILESTONE_MISSING,
            EventStatus::Failed,
            "the application did not report the terminal content-frame milestone",
        ),
        RecordEnd::Exited(status) if native_record_completed(*status, trace) => return None,
        RecordEnd::Exited(_) => (
            ERROR_NATIVE_RECORD_FAILED,
            EventStatus::Failed,
            "xctrace record failed",
        ),
    };
    Some(NativeFailure {
        category,
        status: "runtime_error",
        event_status,
        event_name: EventName::NativeRecordCompleted,
        message,
    })
}

fn run_native_process(options: &RunOptions, app: &Path, trace: &Path) -> Result<NativeRecord> {
    fs::create_dir_all(&options.output).context("could not create native result directory")?;
    let child = ProcessCommand::new("xcrun")
        .env("KITLING_HARNESS_HOME", &options.fixture)
        .args(native_process_arguments(options, app, trace))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| failure(EXIT_RUNTIME, "could not launch xctrace"))?;
    wait_for_native_record(
        child,
        Duration::from_millis(options.duration_ms.saturating_add(NATIVE_RECORD_GRACE_MS)),
        &options.output.join(APP_LEDGER_FILE),
    )
}

/// Builds the xctrace argv, including arguments owned by the launched application.
///
/// The `--` argument is xctrace's boundary. Everything after it is passed to the app,
/// including the fixture's explicit data root, so native startup cannot fall back to a user's
/// default Library.
fn native_process_arguments(options: &RunOptions, app: &Path, trace: &Path) -> Vec<OsString> {
    let seconds = options.duration_ms.max(1).div_ceil(1_000);
    let time_limit = format!("{seconds}s");
    let mut arguments = vec![
        OsString::from("xctrace"),
        OsString::from("record"),
        OsString::from("--template"),
        OsString::from(NATIVE_TEMPLATE),
        OsString::from("--output"),
    ];
    arguments.push(trace.as_os_str().to_owned());
    arguments.push(OsString::from("--time-limit"));
    arguments.push(OsString::from(time_limit));
    // `--env` reaches the launched app itself; `--launch` must be the last xctrace option.
    let mut harness_home = OsString::from("KITLING_HARNESS_HOME=");
    harness_home.push(&options.fixture);
    arguments.extend([
        OsString::from("--no-prompt"),
        OsString::from("--env"),
        harness_home,
        OsString::from("--launch"),
        OsString::from("--"),
    ]);
    arguments.push(app.as_os_str().to_owned());
    arguments.push(OsString::from("--data-dir"));
    arguments.push(options.fixture.as_os_str().to_owned());
    arguments.push(OsString::from("--performance-output"));
    arguments.push(options.output.join(APP_LEDGER_FILE).as_os_str().to_owned());
    arguments
}

fn read_app_ledger(path: &Path) -> Result<Option<Vec<AppMilestone>>> {
    let Ok(metadata) = fs::metadata(path) else {
        return Ok(None);
    };
    if metadata.len() > MAX_APP_LEDGER_BYTES {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "application performance ledger is too large",
        ));
    }
    let contents = fs::read_to_string(path).map_err(|_| {
        failure(
            EXIT_INVALID_ARTIFACT,
            "application performance ledger is not valid text",
        )
    })?;
    let mut milestones = Vec::new();
    for (index, line) in contents.lines().enumerate() {
        if line.is_empty() {
            continue;
        }
        let milestone = serde_json::from_str::<AppMilestone>(line).map_err(|_| {
            failure(
                EXIT_INVALID_ARTIFACT,
                "application performance ledger is invalid",
            )
        })?;
        if milestone.schema_version != APP_LEDGER_SCHEMA_VERSION
            || milestone.sequence != u64::try_from(milestones.len()).unwrap_or(u64::MAX)
            || !is_safe_field(&milestone.name, 64)
            || !milestone
                .name
                .chars()
                .all(|character| character.is_ascii_lowercase() || character == '_')
            || !matches!(milestone.phase.as_str(), "event" | "start" | "end")
            || milestones
                .last()
                .is_some_and(|previous: &AppMilestone| previous.elapsed_ns > milestone.elapsed_ns)
        {
            return Err(failure(
                EXIT_INVALID_ARTIFACT,
                "application performance ledger is invalid",
            ));
        }
        milestones.push(milestone);
        if index >= 256 {
            return Err(failure(
                EXIT_INVALID_ARTIFACT,
                "application performance ledger has too many events",
            ));
        }
    }
    Ok(Some(milestones))
}

fn native_record_completed(status: ExitStatus, trace: &Path) -> bool {
    trace.exists()
        && (status.success() || status.code() == Some(NATIVE_RECORD_TIME_LIMIT_EXIT_CODE))
}

/// How a bounded xctrace recording ended.
#[derive(Debug)]
enum RecordEnd {
    /// xctrace exited on its own before the deadline.
    Exited(ExitStatus),
    /// The deadline passed and the runner stopped xctrace.
    TimedOut,
}

/// A finished xctrace recording as the runner observed it.
#[derive(Debug)]
struct NativeRecord {
    end: RecordEnd,
    /// The app's ledger reported the terminal content-frame milestone while xctrace ran.
    terminal_milestone_seen: bool,
}

fn wait_for_native_record(
    mut child: Child,
    timeout: Duration,
    ledger_path: &Path,
) -> Result<NativeRecord> {
    let deadline = Instant::now() + timeout;
    let mut terminal_milestone_seen = false;
    loop {
        if !terminal_milestone_seen {
            terminal_milestone_seen = app_ledger_has_terminal_milestone(ledger_path);
        }
        if let Some(status) = child.try_wait().context("could not poll xctrace")? {
            return Ok(NativeRecord {
                end: RecordEnd::Exited(status),
                terminal_milestone_seen,
            });
        }
        if Instant::now() >= deadline {
            stop_native_record(&mut child, NATIVE_INTERRUPT_GRACE);
            return Ok(NativeRecord {
                end: RecordEnd::TimedOut,
                terminal_milestone_seen,
            });
        }
        thread::sleep(NATIVE_RECORD_POLL);
    }
}

/// Stops a recording that outlived its deadline.
///
/// xctrace stops recording and finalizes the trace on SIGINT (as on Ctrl-C), which a kill would
/// prevent; `xcrun` execs xctrace, so the child is xctrace itself. A recording still running
/// `grace` after the interrupt is killed. The run is a timeout either way, so a failure to
/// signal or reap the child is a warning, not an error.
fn stop_native_record(child: &mut Child, grace: Duration) {
    if let Err(error) = kill_process(Pid::from_child(child), Signal::INT) {
        eprintln!("perf: could not interrupt xctrace: {error}");
    }
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => thread::sleep(NATIVE_RECORD_POLL),
            Ok(None) => {
                eprintln!(
                    "perf: xctrace did not stop within {grace:?} of an interrupt; killing it"
                );
                break;
            }
            Err(error) => {
                eprintln!("perf: could not poll interrupted xctrace, killing it: {error}");
                break;
            }
        }
    }
    if let Err(error) = child.kill() {
        eprintln!("perf: could not kill xctrace: {error}");
        return;
    }
    if let Err(error) = child.wait() {
        eprintln!("perf: could not reap killed xctrace: {error}");
    }
}

fn app_ledger_has_terminal_milestone(path: &Path) -> bool {
    read_app_ledger(path).is_ok_and(|milestones| {
        milestones.is_some_and(|milestones| {
            milestones
                .iter()
                .any(|milestone| milestone.name == NATIVE_TERMINAL_MILESTONE)
        })
    })
}

/// How the app xctrace launched was stopped after its recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppTermination {
    /// No process carried the run's ledger path: the app had exited, or never started.
    NotRunning,
    /// The app exited on SIGTERM.
    Terminated,
    /// The app outlived SIGTERM's grace and was killed.
    Killed,
    /// Processes could not be listed, or the app outlived SIGKILL.
    Failed,
}

impl AppTermination {
    /// The `native_app_terminated` event status: a kill is a SIGTERM grace that timed out.
    const fn event_status(self) -> EventStatus {
        match self {
            Self::NotRunning => EventStatus::Unavailable,
            Self::Terminated => EventStatus::Completed,
            Self::Killed => EventStatus::TimedOut,
            Self::Failed => EventStatus::Failed,
        }
    }
}

/// The app xctrace launched. xctrace neither stops it when the recording ends nor tells the
/// runner its pid, and the app (a menu-bar app whose performance capture forces a window open)
/// never quits on its own. The runner finds it by the run's unique ledger path in its argv and
/// sends SIGTERM, then SIGKILL after `grace`: by [`Self::terminate`] once the recording ends, or
/// on drop when the run fails first.
struct LaunchedApp {
    /// `--performance-output <ledger>`, as the app's argv ends.
    marker: String,
    grace: Duration,
    terminated: bool,
}

impl LaunchedApp {
    fn new(ledger: &Path, grace: Duration) -> Self {
        Self {
            marker: format!("--performance-output {}", ledger.display()),
            grace,
            terminated: false,
        }
    }

    fn terminate(&mut self) -> AppTermination {
        self.terminated = true;
        let Ok(pids) = self.running() else {
            return AppTermination::Failed;
        };
        if pids.is_empty() {
            return AppTermination::NotRunning;
        }
        signal_all(&pids, Signal::TERM);
        if self.wait_until_gone(self.grace) {
            return AppTermination::Terminated;
        }
        signal_all(&self.running().unwrap_or(pids), Signal::KILL);
        if self.wait_until_gone(NATIVE_APP_KILL_GRACE) {
            AppTermination::Killed
        } else {
            AppTermination::Failed
        }
    }

    /// Polls until no process carries the ledger path. A process that exited but is not yet
    /// reaped lists without its arguments, so it no longer counts.
    fn wait_until_gone(&self, grace: Duration) -> bool {
        let deadline = Instant::now() + grace;
        loop {
            if self.running().is_ok_and(|pids| pids.is_empty()) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(NATIVE_APP_POLL);
        }
    }

    /// Every other process whose argv carries the ledger path.
    fn running(&self) -> Result<Vec<Pid>> {
        let output = ProcessCommand::new("ps")
            .args(["-axww", "-o", "pid=", "-o", "args="])
            .stderr(Stdio::null())
            .output()
            .context("could not list processes")?;
        anyhow::ensure!(output.status.success(), "could not list processes");
        let own = std::process::id();
        let followed = format!("{} ", self.marker);
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let (pid, args) = line.trim_start().split_once(' ')?;
                let args = args.trim_end();
                if !(args.ends_with(&self.marker) || args.contains(&followed)) {
                    return None;
                }
                let pid = pid.parse::<i32>().ok()?;
                if u32::try_from(pid).ok() == Some(own) {
                    return None;
                }
                Pid::from_raw(pid)
            })
            .collect())
    }
}

impl Drop for LaunchedApp {
    fn drop(&mut self) {
        if !self.terminated && self.terminate() == AppTermination::Failed {
            eprintln!("perf: could not stop the launched app");
        }
    }
}

fn signal_all(pids: &[Pid], signal: Signal) {
    for pid in pids {
        // A process that exited since it was listed is already what the runner wants.
        let _ = kill_process(*pid, signal);
    }
}

fn finish_native_failure(
    artifact: &mut PerformanceArtifact,
    options: &RunOptions,
    native_failure: NativeFailure,
    run_started: Instant,
) -> Result<()> {
    native_failure.status.clone_into(&mut artifact.status);
    artifact.error_category = Some(native_failure.category.to_owned());
    artifact.push_event(
        native_failure.event_name,
        native_failure.event_status,
        Some(elapsed_nanos(run_started)),
    );
    artifact.push_event(
        EventName::ScenarioFailed,
        EventStatus::Failed,
        Some(elapsed_nanos(run_started)),
    );
    artifact.finished_at = now();
    emit_artifact(&options.output, artifact, options.json)?;
    Err(failure(
        native_failure_exit_code(native_failure.category),
        native_failure.message,
    ))
}

struct NativeFailure {
    category: &'static str,
    status: &'static str,
    event_status: EventStatus,
    event_name: EventName,
    message: &'static str,
}

pub(super) fn native_failure_exit_code(category: &str) -> u8 {
    match category {
        ERROR_NATIVE_APP_TARGET_INVALID | ERROR_NATIVE_APP_NOT_RUNNABLE => EXIT_USAGE,
        ERROR_REQUIRED_TOOL_UNAVAILABLE
        | ERROR_NATIVE_TEMPLATE_UNAVAILABLE
        | ERROR_NATIVE_DEVICE_UNAVAILABLE => EXIT_TOOL_UNAVAILABLE,
        ERROR_NATIVE_RECORD_TIMEOUT
        | ERROR_NATIVE_RECORD_CANCELLED
        | ERROR_NATIVE_RECORD_FAILED
        | ERROR_NATIVE_TRACE_MISSING
        | ERROR_NATIVE_TERMINAL_MILESTONE_MISSING => EXIT_RUNTIME,
        _ => EXIT_INVALID_ARTIFACT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_process_arguments_forward_fixture_after_xctrace_boundary() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let fixture = temporary.path().join("fixture with spaces");
        let options = RunOptions {
            scenario: "native-startup".to_owned(),
            fixture: fixture.clone(),
            output: temporary.path().join("result"),
            cache_state: "warm_app".to_owned(),
            app: None,
            duration_ms: 1_001,
            json: false,
        };
        let app = temporary.path().join("kitling");
        let trace = temporary.path().join(NATIVE_TRACE_FILE);

        let arguments = native_process_arguments(&options, &app, &trace);
        assert_eq!(
            arguments,
            vec![
                OsString::from("xctrace"),
                OsString::from("record"),
                OsString::from("--template"),
                OsString::from(NATIVE_TEMPLATE),
                OsString::from("--output"),
                trace.as_os_str().to_owned(),
                OsString::from("--time-limit"),
                OsString::from("2s"),
                OsString::from("--no-prompt"),
                OsString::from("--env"),
                OsString::from(format!("KITLING_HARNESS_HOME={}", fixture.display())),
                OsString::from("--launch"),
                OsString::from("--"),
                app.as_os_str().to_owned(),
                OsString::from("--data-dir"),
                fixture.as_os_str().to_owned(),
                OsString::from("--performance-output"),
                temporary
                    .path()
                    .join("result")
                    .join(APP_LEDGER_FILE)
                    .as_os_str()
                    .to_owned(),
            ]
        );
        Ok(())
    }

    #[test]
    fn native_process_arguments_use_bundle_executable_and_forward_fixture() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let app = temporary.path().join("Kitling.app");
        let macos = app.join("Contents").join("MacOS");
        fs::create_dir_all(&macos)?;
        fs::write(
            app.join("Contents").join("Info.plist"),
            "<plist><dict><key>CFBundleExecutable</key><string>kitling-native</string></dict></plist>",
        )?;
        let executable = macos.join("kitling-native");
        fs::write(&executable, b"binary")?;
        let fixture = temporary.path().join("fixture");
        let options = RunOptions {
            scenario: "native-startup".to_owned(),
            fixture: fixture.clone(),
            output: temporary.path().join("result"),
            cache_state: "warm_app".to_owned(),
            app: Some(app.clone()),
            duration_ms: 10_000,
            json: false,
        };
        let trace = temporary.path().join(NATIVE_TRACE_FILE);

        let launch_target = resolve_app_launch_target(&app).ok_or_else(|| {
            failure(
                EXIT_INVALID_ARTIFACT,
                "test bundle should resolve to its declared executable",
            )
        })?;
        let arguments = native_process_arguments(&options, &launch_target, &trace);
        let boundary = arguments
            .iter()
            .position(|argument| argument == "--")
            .ok_or_else(|| failure(EXIT_INVALID_ARTIFACT, "xctrace launch boundary is missing"))?;
        assert_eq!(arguments[boundary + 1], executable.as_os_str());
        assert_eq!(arguments[boundary + 2], OsString::from("--data-dir"));
        assert_eq!(arguments[boundary + 3], fixture.as_os_str());
        assert_eq!(
            arguments[boundary + 4],
            OsString::from("--performance-output")
        );
        assert_eq!(
            arguments[boundary + 5],
            temporary
                .path()
                .join("result")
                .join(APP_LEDGER_FILE)
                .as_os_str()
        );
        Ok(())
    }

    #[test]
    fn app_ledger_import_accepts_monotonic_privacy_safe_events() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let path = temporary.path().join(APP_LEDGER_FILE);
        let events = [
            AppMilestone {
                schema_version: APP_LEDGER_SCHEMA_VERSION,
                sequence: 0,
                name: "process_entry".to_owned(),
                phase: "event".to_owned(),
                elapsed_ns: 0,
                resident_bytes: None,
            },
            AppMilestone {
                schema_version: APP_LEDGER_SCHEMA_VERSION,
                sequence: 1,
                name: "page_received".to_owned(),
                phase: "event".to_owned(),
                elapsed_ns: 42,
                resident_bytes: None,
            },
        ];
        let contents = events
            .iter()
            .map(serde_json::to_string)
            .collect::<std::result::Result<Vec<_>, _>>()?
            .join("\n");
        fs::write(&path, contents)?;

        assert_eq!(read_app_ledger(&path)?, Some(events.to_vec()));
        Ok(())
    }

    #[test]
    fn app_ledger_import_rejects_non_monotonic_or_path_bearing_events() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let path = temporary.path().join(APP_LEDGER_FILE);
        fs::write(
            &path,
            serde_json::to_string(&AppMilestone {
                schema_version: APP_LEDGER_SCHEMA_VERSION,
                sequence: 0,
                name: "fixture_root_/tmp".to_owned(),
                phase: "event".to_owned(),
                elapsed_ns: 1,
                resident_bytes: None,
            })?,
        )?;

        assert!(read_app_ledger(&path).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn native_record_accepts_a_trace_completed_by_the_time_limit() -> Result<()> {
        use std::os::unix::process::ExitStatusExt;

        let temporary = tempfile::tempdir()?;
        let trace = temporary.path().join(NATIVE_TRACE_FILE);
        fs::create_dir(&trace)?;
        let time_limit_status = ExitStatus::from_raw(NATIVE_RECORD_TIME_LIMIT_EXIT_CODE << 8);
        let failed_status = ExitStatus::from_raw(1 << 8);

        assert!(native_record_completed(time_limit_status, &trace));
        assert!(!native_record_completed(failed_status, &trace));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn native_record_reports_an_exit_or_a_timeout() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let ledger = temporary.path().join(APP_LEDGER_FILE);

        let exited = ProcessCommand::new("true").spawn()?;
        let record = wait_for_native_record(exited, Duration::from_secs(60), &ledger)?;
        assert!(matches!(record.end, RecordEnd::Exited(status) if status.success()));
        assert!(!record.terminal_milestone_seen);

        let overdue = ProcessCommand::new("sleep").arg("60").spawn()?;
        let record = wait_for_native_record(overdue, Duration::ZERO, &ledger)?;
        assert!(matches!(record.end, RecordEnd::TimedOut));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn stopping_a_record_interrupts_it_first() -> Result<()> {
        use std::os::unix::process::ExitStatusExt;

        let mut child = ProcessCommand::new("sleep").arg("60").spawn()?;
        stop_native_record(&mut child, Duration::from_secs(60));

        let status = child.try_wait()?.context("the stopped child is reaped")?;
        assert_eq!(status.signal(), Some(Signal::INT.as_raw()));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn stopping_a_record_kills_one_that_ignores_the_interrupt() -> Result<()> {
        use std::{
            io::{BufRead, BufReader},
            os::unix::process::ExitStatusExt,
        };

        let mut child = ProcessCommand::new("sh")
            .args(["-c", "trap '' INT; echo ready; exec sleep 60"])
            .stdout(Stdio::piped())
            .spawn()?;
        // Signal only once the shell ignores SIGINT, which `exec` passes on to sleep.
        let mut ready = String::new();
        BufReader::new(child.stdout.take().context("stdout is piped")?).read_line(&mut ready)?;
        stop_native_record(&mut child, Duration::ZERO);

        let status = child.try_wait()?.context("the stopped child is reaped")?;
        assert_eq!(status.signal(), Some(Signal::KILL.as_raw()));
        Ok(())
    }

    /// A stand-in for the launched app: a shell, not a child that execs away, whose argv ends
    /// with the run's ledger path as the app's does. `prelude` runs before it reports ready.
    #[cfg(unix)]
    fn launch_app_stand_in(ledger: &Path, prelude: &str) -> Result<Child> {
        use std::io::{BufRead, BufReader};

        let mut child = ProcessCommand::new("sh")
            .arg("-c")
            .arg(format!(
                "{prelude} echo ready; while :; do sleep 0.05; done"
            ))
            .arg("kitling-stand-in")
            .arg("--performance-output")
            .arg(ledger)
            .stdout(Stdio::piped())
            .spawn()?;
        // Signal only once the shell runs its loop, past any trap the prelude set.
        let mut ready = String::new();
        BufReader::new(child.stdout.take().context("stdout is piped")?).read_line(&mut ready)?;
        Ok(child)
    }

    #[cfg(unix)]
    #[test]
    fn terminating_the_launched_app_stops_the_process_named_by_the_ledger_path() -> Result<()> {
        use std::os::unix::process::ExitStatusExt;

        let temporary = tempfile::tempdir()?;
        let ledger = temporary.path().join(APP_LEDGER_FILE);
        let mut child = launch_app_stand_in(&ledger, "")?;
        let mut launched = LaunchedApp::new(&ledger, Duration::from_secs(5));

        assert_eq!(launched.terminate(), AppTermination::Terminated);
        assert_eq!(child.wait()?.signal(), Some(Signal::TERM.as_raw()));
        assert_eq!(
            AppTermination::Terminated.event_status(),
            EventStatus::Completed
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn terminating_the_launched_app_kills_one_that_ignores_the_term() -> Result<()> {
        use std::os::unix::process::ExitStatusExt;

        let temporary = tempfile::tempdir()?;
        let ledger = temporary.path().join(APP_LEDGER_FILE);
        let mut child = launch_app_stand_in(&ledger, "trap '' TERM;")?;
        let mut launched = LaunchedApp::new(&ledger, Duration::from_millis(200));

        assert_eq!(launched.terminate(), AppTermination::Killed);
        assert_eq!(child.wait()?.signal(), Some(Signal::KILL.as_raw()));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_dropped_launch_guard_stops_the_app_and_spares_other_runs() -> Result<()> {
        use std::os::unix::process::ExitStatusExt;

        let temporary = tempfile::tempdir()?;
        let ledger = temporary.path().join(APP_LEDGER_FILE);
        let other_ledger = temporary.path().join("other").join(APP_LEDGER_FILE);
        let mut child = launch_app_stand_in(&ledger, "")?;
        let mut other = launch_app_stand_in(&other_ledger, "")?;

        drop(LaunchedApp::new(&ledger, Duration::from_secs(5)));
        assert_eq!(child.wait()?.signal(), Some(Signal::TERM.as_raw()));
        assert!(
            other.try_wait()?.is_none(),
            "another run's app keeps running"
        );

        let mut finished = LaunchedApp::new(&other_ledger, Duration::from_secs(5));
        assert_eq!(finished.terminate(), AppTermination::Terminated);
        other.wait()?;
        assert_eq!(finished.terminate(), AppTermination::NotRunning);
        Ok(())
    }
}
