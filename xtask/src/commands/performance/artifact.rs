//! The result artifact: its schema, how a run builds and writes it, and how it is validated.

use std::{
    collections::BTreeMap,
    env, fs,
    path::{Component, Path},
    time::Instant,
};

use anyhow::Result;
use chrono::{SecondsFormat, Utc};
use domain::digest::finalize_hex;
use gpui_verify_xtask::write_json_atomic;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    MAX_NATIVE_DURATION_MS, RunOptions,
    fixture::{FixtureLimits, FixtureValidation, fixture_info, reject_symlink_root},
    native::{
        ERROR_NATIVE_APP_NOT_RUNNABLE, ERROR_NATIVE_APP_TARGET_INVALID,
        ERROR_NATIVE_DEVICE_UNAVAILABLE, ERROR_NATIVE_RECORD_CANCELLED, ERROR_NATIVE_RECORD_FAILED,
        ERROR_NATIVE_RECORD_TIMEOUT, ERROR_NATIVE_TEMPLATE_UNAVAILABLE,
        ERROR_NATIVE_TERMINAL_MILESTONE_MISSING, ERROR_NATIVE_TRACE_MISSING,
        ERROR_REQUIRED_TOOL_UNAVAILABLE,
    },
    preflight::{NATIVE_TEMPLATE, NativePreflight, safe_basename, safe_inventory_labels},
};
use crate::{
    commands::{EXIT_INVALID_ARTIFACT, failure},
    support::provenance::{CACHE_STATES, Provenance, digest_file, provenance},
};

pub(super) const ARTIFACT_SCHEMA_VERSION: u32 = 4;
const EVENT_SCHEMA_VERSION: u32 = 1;
pub(super) const SCENARIO_VERSION: u32 = 2;
pub(super) const APP_LEDGER_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FixtureInfo {
    pub manifest_name: String,
    pub manifest_file: String,
    pub manifest_digest: String,
    pub fixture_digest: String,
    pub dimensions: BTreeMap<String, String>,
    pub cache_state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Metric {
    pub name: String,
    pub unit: String,
    pub samples: usize,
    pub minimum: u64,
    pub median: u64,
    pub p95: u64,
    pub maximum: u64,
    pub sample_policy: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppMilestone {
    pub schema_version: u32,
    pub sequence: u64,
    pub name: String,
    pub phase: String,
    pub elapsed_ns: u64,
    /// The app's resident memory, on its `resident_memory` sample.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resident_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EventName {
    ScenarioStarted,
    FixtureValidated,
    WarmupCompleted,
    MeasurementCompleted,
    ScenarioCompleted,
    ScenarioFailed,
    NativePreflightCompleted,
    ProcessLaunch,
    NativeRecordStarted,
    NativeRecordCompleted,
    /// The runner stopped the app xctrace launched: completed on SIGTERM, timed out when it
    /// needed SIGKILL, unavailable when it had already exited.
    NativeAppTerminated,
    NativeSignpostExtractionUnavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EventStatus {
    Started,
    Completed,
    Unavailable,
    Failed,
    TimedOut,
    Cancelled,
}

/// A privacy-safe, versioned diagnostic event.
///
/// Event payloads deliberately contain no paths, resource identifiers, prompts, or content.
/// `runner_elapsed_ns` is the xtask runner's own stage duration, never an app milestone claim.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiagnosticEvent {
    pub schema_version: u32,
    pub sequence: u32,
    pub run_id: String,
    pub fixture_digest: String,
    pub name: EventName,
    pub status: EventStatus,
    pub runner_elapsed_ns: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PerformanceArtifact {
    pub schema_version: u32,
    pub scenario: String,
    pub scenario_version: u32,
    pub run_id: String,
    pub provenance: Provenance,
    pub fixture: FixtureInfo,
    pub limits: FixtureLimits,
    pub started_at: String,
    pub finished_at: String,
    pub metrics: Vec<Metric>,
    #[serde(default)]
    pub app_milestones: Vec<AppMilestone>,
    pub events: Vec<DiagnosticEvent>,
    pub artifacts: Vec<String>,
    pub preflight: Option<NativePreflight>,
    pub status: String,
    pub error_category: Option<String>,
}

/// A run's artifact before any stage has run.
pub(super) fn new_artifact(
    options: &RunOptions,
    validation: &FixtureValidation,
) -> Result<PerformanceArtifact> {
    let fixture = fixture_info(validation, &options.cache_state, &options.fixture)?;
    let started_at = now();
    Ok(PerformanceArtifact {
        schema_version: ARTIFACT_SCHEMA_VERSION,
        scenario: options.scenario.clone(),
        scenario_version: SCENARIO_VERSION,
        run_id: opaque_run_id(&fixture.fixture_digest),
        provenance: provenance(current_executable_digest()?, &options.cache_state)?,
        fixture,
        limits: FixtureLimits::default(),
        finished_at: started_at.clone(),
        started_at,
        metrics: Vec::new(),
        app_milestones: Vec::new(),
        events: Vec::new(),
        artifacts: Vec::new(),
        preflight: None,
        status: "ok".to_owned(),
        error_category: None,
    })
}

/// Headless scenarios measure xtask itself; native-startup replaces this with the app's digest.
fn current_executable_digest() -> Result<String> {
    match env::current_exe() {
        Ok(path) if path.is_file() => digest_file(&path),
        _ => Ok("unknown".to_owned()),
    }
}

impl PerformanceArtifact {
    /// Appends the next diagnostic event of this run.
    pub(super) fn push_event(
        &mut self,
        name: EventName,
        status: EventStatus,
        runner_elapsed_ns: Option<u64>,
    ) {
        self.events.push(DiagnosticEvent {
            schema_version: EVENT_SCHEMA_VERSION,
            sequence: u32::try_from(self.events.len()).unwrap_or(u32::MAX),
            run_id: self.run_id.clone(),
            fixture_digest: self.fixture.fixture_digest.clone(),
            name,
            status,
            runner_elapsed_ns,
        });
    }
}

fn opaque_run_id(fixture_digest: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(fixture_digest.as_bytes());
    digest.update(
        Utc::now()
            .timestamp_nanos_opt()
            .unwrap_or_default()
            .to_le_bytes(),
    );
    digest.update(std::process::id().to_le_bytes());
    let full = finalize_hex(digest);
    format!("run-{}", &full[..16])
}

pub(super) fn elapsed_nanos(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

pub(super) fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(super) fn emit_artifact(
    output: &Path,
    artifact: &PerformanceArtifact,
    json: bool,
) -> Result<()> {
    reject_symlink_root(output, "artifact output")?;
    fs::create_dir_all(output)?;
    write_json_atomic(&output.join("result.json"), artifact)?;
    if json {
        println!("{}", serde_json::to_string_pretty(artifact)?);
    } else {
        println!("result.json");
    }
    Ok(())
}

pub(super) fn read_artifact(path: &Path) -> Result<PerformanceArtifact> {
    let bytes =
        fs::read(path).map_err(|_| failure(EXIT_INVALID_ARTIFACT, "could not read artifact"))?;
    let artifact: PerformanceArtifact = serde_json::from_slice(&bytes)
        .map_err(|_| failure(EXIT_INVALID_ARTIFACT, "could not parse artifact"))?;
    validate_artifact(&artifact)?;
    Ok(artifact)
}

fn validate_artifact(artifact: &PerformanceArtifact) -> Result<()> {
    if artifact.schema_version != ARTIFACT_SCHEMA_VERSION
        || artifact.scenario_version != SCENARIO_VERSION
    {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "artifact schema or scenario version is unsupported",
        ));
    }
    if !CACHE_STATES.contains(&artifact.fixture.cache_state.as_str()) {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "artifact contains an unsupported cache state",
        ));
    }
    validate_artifact_identity(artifact)?;
    validate_artifact_events(artifact)?;
    validate_app_milestones(artifact)?;
    validate_artifact_metrics(artifact)?;
    validate_artifact_preflight(artifact)
}

fn validate_artifact_identity(artifact: &PerformanceArtifact) -> Result<()> {
    if artifact.scenario.is_empty()
        || artifact.run_id.len() != 20
        || !artifact.run_id.starts_with("run-")
        || !artifact.run_id[4..]
            .chars()
            .all(|character| character.is_ascii_hexdigit())
        || !is_safe_relative_path(&artifact.fixture.manifest_file)
        || artifact.fixture.manifest_file.contains('/')
        || artifact.fixture.manifest_file.contains('\\')
        || artifact.fixture.manifest_name.is_empty()
        || !artifact.fixture.manifest_name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
        || !is_hex_digest(&artifact.fixture.manifest_digest)
        || !is_hex_digest(&artifact.fixture.fixture_digest)
        || !is_safe_field(&artifact.provenance.commit, 128)
        || !is_safe_field(&artifact.provenance.toolchain, 512)
        || !is_safe_field(&artifact.provenance.gpui_revision, 128)
        || !is_safe_field(&artifact.provenance.os, 128)
        || !is_safe_field(&artifact.provenance.hardware, 128)
        || !is_safe_field(&artifact.provenance.binary_profile, 32)
        || !is_hex_or_unknown(&artifact.provenance.binary_digest)
        || !is_safe_field(&artifact.started_at, 128)
        || !is_safe_field(&artifact.finished_at, 128)
        || !matches!(
            artifact.status.as_str(),
            "ok" | "tool_unavailable" | "invalid" | "runtime_error"
        )
    {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "artifact provenance is incomplete",
        ));
    }
    if artifact
        .artifacts
        .iter()
        .any(|path| !is_safe_relative_path(path))
    {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "artifact contains an unsafe relative path",
        ));
    }
    Ok(())
}

fn validate_artifact_events(artifact: &PerformanceArtifact) -> Result<()> {
    if artifact.events.iter().enumerate().any(|(index, event)| {
        event.schema_version != EVENT_SCHEMA_VERSION
            || event.sequence != u32::try_from(index).unwrap_or(u32::MAX)
            || event.run_id != artifact.run_id
            || event.fixture_digest != artifact.fixture.fixture_digest
    }) {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "artifact contains invalid diagnostic events",
        ));
    }
    Ok(())
}

fn validate_app_milestones(artifact: &PerformanceArtifact) -> Result<()> {
    if artifact
        .app_milestones
        .iter()
        .enumerate()
        .any(|(index, milestone)| {
            milestone.schema_version != APP_LEDGER_SCHEMA_VERSION
                || milestone.sequence != u64::try_from(index).unwrap_or(u64::MAX)
                || !is_safe_field(&milestone.name, 64)
                || !milestone
                    .name
                    .chars()
                    .all(|character| character.is_ascii_lowercase() || character == '_')
                || !matches!(milestone.phase.as_str(), "event" | "start" | "end")
        })
        || artifact
            .app_milestones
            .windows(2)
            .any(|window| window[0].elapsed_ns > window[1].elapsed_ns)
    {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "artifact contains invalid application milestones",
        ));
    }
    Ok(())
}

fn validate_artifact_metrics(artifact: &PerformanceArtifact) -> Result<()> {
    if artifact.metrics.iter().any(|metric| {
        !matches!(
            metric.name.as_str(),
            "native_discovery"
                | "native_discovery_first_observation"
                | "source_recheck"
                | "native_trace_recorded"
        ) || !matches!(metric.unit.as_str(), "ns" | "boolean")
            || metric.samples == 0
            || !is_safe_field(&metric.sample_policy, 256)
    }) {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "artifact contains an unsupported metric",
        ));
    }
    let expected_metric = match artifact.scenario.as_str() {
        "discovery" => "native_discovery",
        "first-observation" => "native_discovery_first_observation",
        "source-recheck" => "source_recheck",
        "native-startup" => "native_trace_recorded",
        _ => {
            return Err(failure(
                EXIT_INVALID_ARTIFACT,
                "artifact contains an unsupported scenario",
            ));
        }
    };
    if artifact.status == "ok"
        && !artifact
            .metrics
            .iter()
            .any(|metric| metric.name == expected_metric)
    {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "successful artifact is missing its requested metric",
        ));
    }
    if artifact.status == "tool_unavailable" && !artifact.metrics.is_empty() {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "tool-unavailable artifact must not contain timing metrics",
        ));
    }
    Ok(())
}

fn validate_artifact_preflight(artifact: &PerformanceArtifact) -> Result<()> {
    if artifact.error_category.as_deref().is_some_and(|category| {
        !matches!(
            category,
            ERROR_REQUIRED_TOOL_UNAVAILABLE
                | ERROR_NATIVE_APP_TARGET_INVALID
                | ERROR_NATIVE_APP_NOT_RUNNABLE
                | ERROR_NATIVE_TEMPLATE_UNAVAILABLE
                | ERROR_NATIVE_DEVICE_UNAVAILABLE
                | ERROR_NATIVE_RECORD_TIMEOUT
                | ERROR_NATIVE_RECORD_CANCELLED
                | ERROR_NATIVE_RECORD_FAILED
                | ERROR_NATIVE_TRACE_MISSING
                | ERROR_NATIVE_TERMINAL_MILESTONE_MISSING
                | "runtime_failure"
                | "artifact_validation"
        )
    }) {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "artifact contains an unknown error category",
        ));
    }
    if let Some(preflight) = &artifact.preflight
        && (preflight.timeout_ms > MAX_NATIVE_DURATION_MS
            || preflight.requested_template != NATIVE_TEMPLATE
            || !is_safe_field(&preflight.xctrace_version, 128)
            || !is_safe_field(&preflight.timeout_policy, 128)
            || !is_safe_field(&preflight.cancellation_policy, 256)
            || !is_safe_field(&preflight.milestone_limitation, 256)
            || preflight
                .template_limitation
                .as_deref()
                .is_some_and(|value| !is_safe_field(value, 256))
            || preflight
                .app_basename
                .as_deref()
                .is_some_and(|name| safe_basename(Path::new(name)).is_none())
            || preflight
                .available_instruments
                .iter()
                .any(|name| safe_inventory_labels(name).is_empty()))
    {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "artifact contains unsafe native preflight metadata",
        ));
    }
    Ok(())
}

pub(super) fn is_safe_relative_path(value: &str) -> bool {
    let path = Path::new(value);
    !value.is_empty()
        && !path.is_absolute()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

pub(super) fn is_safe_field(value: &str, max_len: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_len
        && !value.contains('/')
        && !value.contains('\\')
        && !value.chars().any(char::is_control)
}

fn is_hex_digest(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|character| character.is_ascii_hexdigit())
}

fn is_hex_or_unknown(value: &str) -> bool {
    !value.is_empty()
        && (value == "unknown"
            || (value.len() <= 128 && value.chars().all(|character| character.is_ascii_hexdigit())))
}

pub(super) fn diagnose(path: &Path) -> Result<()> {
    let artifact = read_artifact(path)?;
    println!("scenario: {}", artifact.scenario);
    println!("status: {}", artifact.status);
    if artifact.status == "tool_unavailable" {
        println!("hypothesis: native profiling tools or an explicit app target were unavailable");
        println!("next: run xcrun --find xctrace and verify the app path before retrying");
    } else if artifact.metrics.is_empty() {
        println!("hypothesis: the scenario completed without a measurable metric");
        println!("next: inspect the error category and rerun with a valid fixture");
    } else {
        for metric in artifact.metrics {
            println!("metric {} p95={} {}", metric.name, metric.p95, metric.unit);
        }
        println!(
            "hypothesis: timing alone cannot establish causality; inspect a compatible native trace"
        );
    }
    Ok(())
}

pub(super) fn explain(path: &Path) -> Result<()> {
    let artifact = read_artifact(path)?;
    println!("{}", serde_json::to_string_pretty(&artifact)?);
    Ok(())
}

#[cfg(test)]
pub(super) fn test_artifact(fixture: FixtureInfo) -> PerformanceArtifact {
    let fixture_digest = fixture.fixture_digest.clone();
    let metric = Metric {
        name: "native_discovery".to_owned(),
        unit: "ns".to_owned(),
        samples: 1,
        minimum: 1,
        median: 1,
        p95: 1,
        maximum: 1,
        sample_policy: "one warm-up excluded; 9 wall-clock samples; setup excluded".to_owned(),
    };
    PerformanceArtifact {
        schema_version: ARTIFACT_SCHEMA_VERSION,
        scenario: "discovery".to_owned(),
        scenario_version: SCENARIO_VERSION,
        run_id: "run-0123456789abcdef".to_owned(),
        provenance: Provenance {
            commit: "test".to_owned(),
            toolchain: "test".to_owned(),
            gpui_revision: "test".to_owned(),
            os: "test".to_owned(),
            hardware: "test".to_owned(),
            binary_profile: "test".to_owned(),
            binary_digest: "unknown".to_owned(),
            cache_state: "warm_fs".to_owned(),
        },
        fixture,
        limits: FixtureLimits::default(),
        started_at: "test".to_owned(),
        finished_at: "test".to_owned(),
        metrics: vec![metric],
        app_milestones: Vec::new(),
        events: vec![DiagnosticEvent {
            schema_version: EVENT_SCHEMA_VERSION,
            sequence: 0,
            run_id: "run-0123456789abcdef".to_owned(),
            fixture_digest,
            name: EventName::ScenarioCompleted,
            status: EventStatus::Completed,
            runner_elapsed_ns: None,
        }],
        artifacts: Vec::new(),
        preflight: None,
        status: "ok".to_owned(),
        error_category: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::performance::native::native_failure_exit_code;

    #[test]
    fn diagnostic_events_are_versioned_and_only_use_opaque_ids() -> Result<()> {
        let event = DiagnosticEvent {
            schema_version: EVENT_SCHEMA_VERSION,
            sequence: 0,
            run_id: "run-0123456789abcdef".to_owned(),
            fixture_digest: "0123456789abcdef".to_owned(),
            name: EventName::NativeSignpostExtractionUnavailable,
            status: EventStatus::Unavailable,
            runner_elapsed_ns: None,
        };
        let json = serde_json::to_string(&event)?;
        assert!(json.contains("run-0123456789abcdef"));
        assert!(json.contains("0123456789abcdef"));
        assert!(!json.contains("/Users/"));
        assert!(!json.contains("workspace.db"));
        assert!(!json.contains("prompt text"));
        Ok(())
    }

    #[test]
    fn native_tool_unavailable_artifacts_have_no_timing_and_stable_exit_classes() {
        let fixture = FixtureInfo {
            manifest_name: "small".to_owned(),
            manifest_file: "small.json".to_owned(),
            manifest_digest: "a".repeat(64),
            fixture_digest: "b".repeat(64),
            dimensions: BTreeMap::new(),
            cache_state: "warm_fs".to_owned(),
        };
        let mut artifact = test_artifact(fixture);
        artifact.status = "tool_unavailable".to_owned();
        artifact.error_category = Some(ERROR_NATIVE_TEMPLATE_UNAVAILABLE.to_owned());
        artifact.metrics.clear();
        assert_eq!(
            native_failure_exit_code(ERROR_NATIVE_TEMPLATE_UNAVAILABLE),
            5
        );
        assert_eq!(native_failure_exit_code(ERROR_NATIVE_RECORD_TIMEOUT), 7);
        assert_eq!(native_failure_exit_code(ERROR_NATIVE_APP_TARGET_INVALID), 2);
        assert!(validate_artifact(&artifact).is_ok());
        assert!(artifact.metrics.is_empty());
    }

    #[test]
    fn successful_artifacts_require_the_scenario_metric() {
        let fixture = FixtureInfo {
            manifest_name: "small".to_owned(),
            manifest_file: "small.json".to_owned(),
            manifest_digest: "a".repeat(64),
            fixture_digest: "b".repeat(64),
            dimensions: BTreeMap::new(),
            cache_state: "warm_fs".to_owned(),
        };
        let mut artifact = test_artifact(fixture);
        artifact.metrics.clear();
        assert!(validate_artifact(&artifact).is_err());
    }
}
