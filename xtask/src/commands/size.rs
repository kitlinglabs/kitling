//! Componentized executable and macOS bundle size reports.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    process::Command as ProcessCommand,
};

use anyhow::{Context, Result};
use chrono::{SecondsFormat, Utc};
use clap::{Args, Subcommand};
use domain::digest::{finalize_hex, sha256_hex};
use gpui_verify_xtask::write_json_atomic;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{EXIT_INCOMPATIBLE, EXIT_INVALID_ARTIFACT, EXIT_REGRESSION, EXIT_USAGE, failure};
use crate::support::provenance::{Provenance, digest_file, provenance, validate_cache_state};

const SCHEMA_VERSION: u32 = 2;
const EVIDENCE_SCHEMA_VERSION: u32 = 1;
const SIZE_SCENARIO_VERSION: u32 = 1;
const SIZE_CACHE_STATE: &str = "not_applicable";

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum Command {
    /// Write size.json for an executable and its app bundle.
    Report {
        #[arg(long)]
        binary: PathBuf,
        #[arg(long)]
        package: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    /// Compare a size report with a baseline.
    Verify {
        #[arg(long)]
        report: PathBuf,
        #[arg(long)]
        baseline: PathBuf,
    },
    /// Print a validated size report.
    Explain {
        #[arg(long)]
        report: PathBuf,
    },
    /// Package a size report and an optional performance artifact as B0/B1/B2 evidence.
    Evidence(EvidenceOptions),
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct EvidenceOptions {
    /// B0, B1, or B2.
    #[arg(long)]
    pub stage: String,
    #[arg(long)]
    pub scenario: String,
    #[arg(long)]
    pub cache_state: String,
    #[arg(long)]
    pub size_report: PathBuf,
    #[arg(long)]
    pub performance_artifact: Option<PathBuf>,
    #[arg(long)]
    pub output: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SizeComponent {
    pub name: String,
    pub bytes: u64,
    pub files: usize,
    pub digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SizeReport {
    pub schema_version: u32,
    pub scenario: String,
    pub scenario_version: u32,
    pub provenance: Provenance,
    pub binary: SizeComponent,
    pub package: SizeComponent,
    pub contents_macos: SizeComponent,
    pub contents_resources: SizeComponent,
    pub resources: Vec<SizeComponent>,
    pub info_plist: SizeComponent,
    pub code_signature: Option<SizeComponent>,
    pub symbols: DebugSymbols,
    pub architecture: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DebugSymbols {
    pub present: bool,
    pub component: Option<SizeComponent>,
    pub uuid: UuidStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UuidStatus {
    pub tool: String,
    pub status: String,
    pub executable: Vec<String>,
    pub debug_symbols: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct SizeComparison {
    name: String,
    baseline_bytes: u64,
    current_bytes: u64,
    delta_bytes: i128,
    delta_percent_basis_points: i64,
    status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct SizeComparisonReport {
    schema_version: u32,
    status: String,
    reason: Option<String>,
    components: Vec<SizeComparison>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct EvidenceIndex {
    schema_version: u32,
    stage: String,
    scenario: String,
    scenario_version: u32,
    cache_state: String,
    status: String,
    promotion_eligible: bool,
    native_tool_unavailable: bool,
    comparison_key: EvidenceComparisonKey,
    artifacts: EvidenceArtifacts,
    created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct EvidenceComparisonKey {
    digest: String,
    size_commit: String,
    performance_commit: String,
    os: String,
    hardware: String,
    toolchain: String,
    gpui_revision: String,
    size_binary_profile: String,
    size_binary_digest: String,
    performance_binary_profile: String,
    performance_binary_digest: String,
    fixture_digest: String,
    fixture_dimensions: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct EvidenceArtifacts {
    size_report: String,
    performance_artifact: Option<String>,
}

pub fn run(command: Command) -> Result<()> {
    match command {
        Command::Report {
            binary,
            package,
            output,
        } => report(&binary, &package, &output),
        Command::Verify { report, baseline } => verify(&report, &baseline),
        Command::Explain { report } => explain(&report),
        Command::Evidence(options) => package_evidence(&options),
    }
}

fn report(binary: &Path, package: &Path, output: &Path) -> Result<()> {
    if !binary.is_file() {
        return Err(failure(EXIT_USAGE, "binary does not exist"));
    }
    if !package.is_dir() {
        return Err(failure(EXIT_USAGE, "package is not a directory"));
    }
    let mut measured = Measurements::default();
    let binary_component = measured.file_component("executable", binary)?;
    let package_component = measured.component("app_bundle", package)?;
    let contents_macos = measured.component("contents_macos", &package.join("Contents/MacOS"))?;
    let resources = package.join("Contents/Resources");
    let contents_resources = measured.component("contents_resources", &resources)?;
    let resource_components = measured.children(&resources)?;
    let info_plist = measured.file_component("info_plist", &package.join("Contents/Info.plist"))?;
    let code_signature =
        measured.optional_component("code_signature", &package.join("Contents/_CodeSignature"))?;
    let symbols = debug_symbols(&mut measured, package, binary)?;
    let architecture = architecture(binary);
    let report = SizeReport {
        schema_version: SCHEMA_VERSION,
        scenario: "size".to_owned(),
        scenario_version: SIZE_SCENARIO_VERSION,
        provenance: provenance(binary_component.digest.clone(), SIZE_CACHE_STATE)?,
        binary: binary_component,
        package: package_component,
        contents_macos,
        contents_resources,
        resources: resource_components,
        info_plist,
        code_signature,
        symbols,
        architecture,
    };
    fs::create_dir_all(output)?;
    let path = output.join("size.json");
    write_json_atomic(&path, &report)?;
    println!("size.json");
    Ok(())
}

/// The size, file count, and digest of one file or folder.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Measured {
    bytes: u64,
    files: usize,
    digest: String,
}

/// Every file and folder measured so far, so each is read and hashed once however many
/// components (the bundle, `Contents/MacOS`, each resource) cover it.
#[derive(Default)]
struct Measurements(HashMap<PathBuf, Measured>);

impl Measurements {
    fn component(&mut self, name: &str, path: &Path) -> Result<SizeComponent> {
        let Measured {
            bytes,
            files,
            digest,
        } = self.measure(path)?;
        Ok(SizeComponent {
            name: name.to_owned(),
            bytes,
            files,
            digest,
        })
    }

    fn file_component(&mut self, name: &str, path: &Path) -> Result<SizeComponent> {
        if !fs::symlink_metadata(path)?.is_file() {
            return Err(failure(EXIT_USAGE, "size input is not a regular file"));
        }
        self.component(name, path)
    }

    fn optional_component(&mut self, name: &str, path: &Path) -> Result<Option<SizeComponent>> {
        match fs::symlink_metadata(path) {
            Ok(_) => self.component(name, path).map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// One component per entry of `folder`, in name order.
    fn children(&mut self, folder: &Path) -> Result<Vec<SizeComponent>> {
        let mut entries = fs::read_dir(folder)?.collect::<std::result::Result<Vec<_>, _>>()?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        entries
            .into_iter()
            .enumerate()
            .map(|(index, entry)| self.component(&format!("resource/{index:04}"), &entry.path()))
            .collect()
    }

    /// Measures `path`, reusing what an earlier walk already measured there.
    fn measure(&mut self, path: &Path) -> Result<Measured> {
        if let Some(measured) = self.0.get(path) {
            return Ok(measured.clone());
        }
        let metadata = fs::symlink_metadata(path).context("could not inspect size path")?;
        if metadata.file_type().is_symlink() {
            return Err(failure(EXIT_USAGE, "size reports reject symlinks"));
        }
        let measured = if metadata.is_file() {
            Measured {
                bytes: metadata.len(),
                files: 1,
                digest: digest_file(path)?,
            }
        } else if metadata.is_dir() {
            self.measure_folder(path)?
        } else {
            return Err(failure(EXIT_USAGE, "size reports reject special files"));
        };
        self.0.insert(path.to_path_buf(), measured.clone());
        Ok(measured)
    }

    fn measure_folder(&mut self, path: &Path) -> Result<Measured> {
        let mut entries = fs::read_dir(path)?.collect::<std::result::Result<Vec<_>, _>>()?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        let mut digest = Sha256::new();
        let mut bytes = 0_u64;
        let mut files = 0_usize;
        for entry in entries {
            let child = self.measure(&entry.path())?;
            bytes = bytes
                .checked_add(child.bytes)
                .ok_or_else(|| failure(EXIT_INVALID_ARTIFACT, "size total overflows"))?;
            files = files
                .checked_add(child.files)
                .ok_or_else(|| failure(EXIT_INVALID_ARTIFACT, "size file count overflows"))?;
            digest.update(entry.file_name().to_string_lossy().as_bytes());
            digest.update(child.digest.as_bytes());
        }
        Ok(Measured {
            bytes,
            files,
            digest: finalize_hex(digest),
        })
    }
}

fn debug_symbols(
    measured: &mut Measurements,
    package: &Path,
    binary: &Path,
) -> Result<DebugSymbols> {
    let executable_probe = uuid_probe(binary);
    let symbols_path = package.with_extension("app.dSYM");
    let component = measured.optional_component("debug_symbols", &symbols_path)?;
    let symbols_probe = component.as_ref().map_or_else(
        || UuidProbe {
            status: "no_dsym".to_owned(),
            uuids: Vec::new(),
        },
        |_| uuid_probe(&symbols_path),
    );
    let status = if executable_probe.status != "ok" {
        executable_probe.status.clone()
    } else if component.is_none() {
        "no_dsym".to_owned()
    } else if symbols_probe.status != "ok" {
        symbols_probe.status.clone()
    } else if executable_probe
        .uuids
        .iter()
        .any(|uuid| symbols_probe.uuids.iter().any(|symbol| symbol == uuid))
    {
        "matched".to_owned()
    } else {
        "mismatch".to_owned()
    };
    Ok(DebugSymbols {
        present: component.is_some(),
        component,
        uuid: UuidStatus {
            tool: "dwarfdump".to_owned(),
            status,
            executable: executable_probe.uuids,
            debug_symbols: symbols_probe.uuids,
        },
    })
}

#[derive(Debug)]
struct UuidProbe {
    status: String,
    uuids: Vec<String>,
}

fn uuid_probe(path: &Path) -> UuidProbe {
    let Ok(output) = ProcessCommand::new("dwarfdump")
        .arg("--uuid")
        .arg(path)
        .output()
    else {
        return UuidProbe {
            status: "tool_unavailable".to_owned(),
            uuids: Vec::new(),
        };
    };
    let uuids = output
        .stdout
        .split(|byte| *byte == b'\n')
        .filter_map(|line| {
            let line = String::from_utf8_lossy(line);
            let mut tokens = line.split_whitespace();
            while let Some(token) = tokens.next() {
                if token.eq_ignore_ascii_case("UUID:") {
                    return tokens.next().map(str::to_ascii_uppercase);
                }
            }
            None
        })
        .collect::<Vec<_>>();
    let status = if !output.status.success() {
        "probe_failed"
    } else if uuids.is_empty() {
        "no_uuid"
    } else {
        "ok"
    };
    UuidProbe {
        status: status.to_owned(),
        uuids,
    }
}

fn architecture(path: &Path) -> String {
    let Some(output) = ProcessCommand::new("file").arg(path).output().ok() else {
        return "unknown".to_owned();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    if text.contains("arm64") {
        "arm64".to_owned()
    } else if text.contains("x86_64") {
        "x86_64".to_owned()
    } else {
        "unknown".to_owned()
    }
}

fn verify(report_path: &Path, baseline_path: &Path) -> Result<()> {
    let current: SizeReport = read_report(report_path)?;
    let baseline: SizeReport = read_report(baseline_path)?;
    if let Some(reason) = incompatible_reason(&current, &baseline) {
        let report = SizeComparisonReport {
            schema_version: SCHEMA_VERSION,
            status: "environment_mismatch".to_owned(),
            reason: Some(reason.to_owned()),
            components: Vec::new(),
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Err(failure(EXIT_INCOMPATIBLE, reason));
    }
    let current_components = component_map(&current);
    let baseline_components = component_map(&baseline);
    let mut comparisons = Vec::new();
    let mut names = current_components
        .keys()
        .chain(baseline_components.keys())
        .cloned()
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    for name in names {
        match (
            current_components.get(&name),
            baseline_components.get(&name),
        ) {
            (Some(current), Some(baseline)) => {
                comparisons.push(compare_component(current, baseline));
            }
            (Some(current), None) => comparisons.push(SizeComparison {
                name,
                baseline_bytes: 0,
                current_bytes: current.bytes,
                delta_bytes: i128::from(current.bytes),
                delta_percent_basis_points: 0,
                status: "missing_baseline_component".to_owned(),
            }),
            (None, Some(baseline)) => comparisons.push(SizeComparison {
                name,
                baseline_bytes: baseline.bytes,
                current_bytes: 0,
                delta_bytes: -i128::from(baseline.bytes),
                delta_percent_basis_points: -10_000,
                status: "missing_current_component".to_owned(),
            }),
            (None, None) => unreachable!("component name came from one of the maps"),
        }
    }
    let has_missing_component = comparisons.iter().any(|comparison| {
        matches!(
            comparison.status.as_str(),
            "missing_baseline_component" | "missing_current_component"
        )
    });
    let has_regression = comparisons
        .iter()
        .any(|comparison| comparison.status == "investigate");
    let status = if has_missing_component {
        "incompatible"
    } else if has_regression {
        "regression"
    } else {
        "pass"
    };
    let report = SizeComparisonReport {
        schema_version: SCHEMA_VERSION,
        status: status.to_owned(),
        reason: None,
        components: comparisons,
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    if report.status == "incompatible" {
        Err(failure(
            EXIT_INCOMPATIBLE,
            "size reports do not contain the same component set",
        ))
    } else if report.status == "regression" {
        Err(failure(
            EXIT_REGRESSION,
            "size growth exceeds the provisional investigation threshold",
        ))
    } else {
        Ok(())
    }
}

fn explain(path: &Path) -> Result<()> {
    let report: SizeReport = read_report(path)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn read_report(path: &Path) -> Result<SizeReport> {
    let report: SizeReport = read_json(path)?;
    if report.schema_version != SCHEMA_VERSION {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            format!(
                "unsupported size report schema {}; expected {}",
                report.schema_version, SCHEMA_VERSION
            ),
        ));
    }
    if report.scenario != "size"
        || report.scenario_version != SIZE_SCENARIO_VERSION
        || report.provenance.binary_digest != report.binary.digest
        || report.provenance.cache_state != SIZE_CACHE_STATE
        || !safe_provenance(&report.provenance)
        || all_components(&report)
            .iter()
            .any(|component| !safe_size_component_name(&component.name))
    {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "size report provenance is incomplete or inconsistent",
        ));
    }
    Ok(report)
}

fn safe_provenance(provenance: &Provenance) -> bool {
    [
        &provenance.commit,
        &provenance.toolchain,
        &provenance.gpui_revision,
        &provenance.os,
        &provenance.hardware,
        &provenance.binary_profile,
        &provenance.binary_digest,
        &provenance.cache_state,
    ]
    .iter()
    .all(|value| {
        !value.is_empty()
            && value.len() <= 512
            && !value.contains('/')
            && !value.contains('\\')
            && !value.chars().any(char::is_control)
    })
}

fn safe_size_component_name(name: &str) -> bool {
    matches!(
        name,
        "executable"
            | "app_bundle"
            | "contents_macos"
            | "contents_resources"
            | "info_plist"
            | "code_signature"
            | "debug_symbols"
    ) || name.strip_prefix("resource/").is_some_and(|index| {
        index.len() == 4 && index.chars().all(|character| character.is_ascii_digit())
    })
}

fn component_map(report: &SizeReport) -> BTreeMap<String, &SizeComponent> {
    let mut components = BTreeMap::new();
    for component in all_components(report) {
        components.insert(component.name.clone(), component);
    }
    components
}

fn all_components(report: &SizeReport) -> Vec<&SizeComponent> {
    let mut components = vec![
        &report.binary,
        &report.package,
        &report.contents_macos,
        &report.contents_resources,
        &report.info_plist,
    ];
    components.extend(report.resources.iter());
    if let Some(component) = &report.code_signature {
        components.push(component);
    }
    if let Some(component) = &report.symbols.component {
        components.push(component);
    }
    components
}

fn incompatible_reason(current: &SizeReport, baseline: &SizeReport) -> Option<&'static str> {
    if current.schema_version != baseline.schema_version {
        return Some("size report schema versions differ");
    }
    if current.provenance.os != baseline.provenance.os {
        return Some("operating systems differ");
    }
    if current.provenance.hardware != baseline.provenance.hardware {
        return Some("hardware differs");
    }
    if current.provenance.toolchain != baseline.provenance.toolchain {
        return Some("toolchains differ");
    }
    if current.provenance.gpui_revision != baseline.provenance.gpui_revision {
        return Some("GPUI revisions differ");
    }
    if current.provenance.binary_profile != baseline.provenance.binary_profile {
        return Some("binary profiles differ");
    }
    if current.provenance.cache_state != baseline.provenance.cache_state {
        return Some("cache states differ");
    }
    if current.architecture != baseline.architecture {
        return Some("binary architectures differ");
    }
    None
}

fn compare_component(current: &SizeComponent, baseline: &SizeComponent) -> SizeComparison {
    let delta = i128::from(current.bytes) - i128::from(baseline.bytes);
    let basis_points = if baseline.bytes == 0 {
        0
    } else {
        let scaled = delta.saturating_mul(10_000);
        i64::try_from(scaled / i128::from(baseline.bytes)).unwrap_or(i64::MAX)
    };
    let status = if delta > 256 * 1024 || basis_points > 300 {
        "investigate"
    } else {
        "within_threshold"
    };
    SizeComparison {
        name: current.name.clone(),
        baseline_bytes: baseline.bytes,
        current_bytes: current.bytes,
        delta_bytes: delta,
        delta_percent_basis_points: basis_points,
        status: status.to_owned(),
    }
}

fn package_evidence(options: &EvidenceOptions) -> Result<()> {
    let stage = normalize_stage(&options.stage)?;
    let scenario = safe_label(&options.scenario, "scenario")?;
    if options.cache_state != SIZE_CACHE_STATE {
        validate_cache_state(&options.cache_state)?;
    }
    let size_report = read_report(&options.size_report)?;
    let performance = options
        .performance_artifact
        .as_deref()
        .map(|path| read_performance_metadata(path, &scenario, &options.cache_state))
        .transpose()?;
    if let Some(performance) = &performance {
        ensure_common_environment(&size_report.provenance, &performance.provenance)?;
    }
    if performance.is_none() && scenario != "size" {
        return Err(failure(
            EXIT_USAGE,
            "a non-size evidence scenario requires --performance-artifact",
        ));
    }
    if performance.is_some() && scenario == "size" {
        return Err(failure(
            EXIT_USAGE,
            "the size scenario cannot include a performance artifact",
        ));
    }

    let comparison_key = evidence_comparison_key(&size_report, performance.as_ref());
    let key_json = serde_json::to_vec(&comparison_key)?;
    let key_digest = sha256_hex(key_json);
    let destination = options
        .output
        .join(stage.to_ascii_lowercase())
        .join(&scenario)
        .join(&options.cache_state)
        .join(&key_digest[..16]);
    if destination.exists() {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "refusing to overwrite existing evidence package",
        ));
    }
    fs::create_dir_all(&destination)?;
    copy_artifact(&options.size_report, &destination.join("size.json"))?;
    let performance_artifact = options
        .performance_artifact
        .as_deref()
        .map(|path| {
            copy_artifact(path, &destination.join("performance.json"))?;
            Ok::<_, anyhow::Error>("performance.json".to_owned())
        })
        .transpose()?;
    let status = performance.as_ref().map_or("complete", |metadata| {
        if metadata.status == "tool_unavailable" {
            "tool_unavailable"
        } else if metadata.status == "ok" {
            "complete"
        } else {
            "runtime_error"
        }
    });
    let native_tool_unavailable = performance.as_ref().is_some_and(|metadata| {
        metadata.status == "tool_unavailable"
            || metadata.error_category.as_deref() == Some("required_tool_unavailable")
    });
    let index = EvidenceIndex {
        schema_version: EVIDENCE_SCHEMA_VERSION,
        stage,
        scenario,
        scenario_version: performance
            .as_ref()
            .map_or(SIZE_SCENARIO_VERSION, |metadata| metadata.scenario_version),
        cache_state: options.cache_state.clone(),
        status: status.to_owned(),
        promotion_eligible: status == "complete",
        native_tool_unavailable,
        comparison_key: EvidenceComparisonKey {
            digest: key_digest,
            ..comparison_key
        },
        artifacts: EvidenceArtifacts {
            size_report: "size.json".to_owned(),
            performance_artifact,
        },
        created_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
    };
    write_json_atomic(&destination.join("evidence.json"), &index)?;
    println!("evidence.json");
    Ok(())
}

fn normalize_stage(stage: &str) -> Result<String> {
    let normalized = stage.to_ascii_uppercase();
    if matches!(normalized.as_str(), "B0" | "B1" | "B2") {
        Ok(normalized)
    } else {
        Err(failure(EXIT_USAGE, "evidence stage must be B0, B1, or B2"))
    }
}

fn safe_label(value: &str, field: &str) -> Result<String> {
    if value.is_empty()
        || value.len() > 64
        || value == "."
        || value == ".."
        || value
            .chars()
            .any(|character| !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_')))
    {
        return Err(failure(
            EXIT_USAGE,
            format!("{field} must be a short alphanumeric label"),
        ));
    }
    Ok(value.to_owned())
}

#[derive(Debug)]
struct PerformanceMetadata {
    scenario_version: u32,
    status: String,
    error_category: Option<String>,
    provenance: Provenance,
    fixture_digest: String,
    fixture_dimensions: BTreeMap<String, String>,
}

fn read_performance_metadata(
    path: &Path,
    expected_scenario: &str,
    expected_cache_state: &str,
) -> Result<PerformanceMetadata> {
    let value: serde_json::Value = read_json(path)?;
    let scenario = json_string(&value, "scenario")?;
    if scenario != expected_scenario {
        return Err(failure(
            EXIT_INCOMPATIBLE,
            "performance artifact scenario does not match evidence scenario",
        ));
    }
    let scenario_version = json_u32(&value, "scenario_version")?;
    let provenance = json_object(&value, "provenance")?;
    let provenance_cache_state = object_string(provenance, "cache_state")?;
    if provenance_cache_state != expected_cache_state {
        return Err(failure(
            EXIT_INCOMPATIBLE,
            "performance artifact cache state does not match evidence package",
        ));
    }
    let fixture = json_object(&value, "fixture")?;
    let fixture_dimensions = object_string_map(fixture, "dimensions")?;
    if !fixture_dimensions.iter().all(|(key, value)| {
        key.chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
            && value.chars().all(|character| character.is_ascii_digit())
    }) {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "performance artifact dimensions are not privacy-safe",
        ));
    }
    let status = json_string(&value, "status")?;
    let metrics = value
        .get("metrics")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            failure(
                EXIT_INVALID_ARTIFACT,
                "performance artifact is missing metrics",
            )
        })?;
    if (status == "ok" && metrics.is_empty())
        || (status == "tool_unavailable" && !metrics.is_empty())
    {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "performance artifact metrics do not match its status",
        ));
    }
    Ok(PerformanceMetadata {
        scenario_version,
        status,
        error_category: value
            .get("error_category")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned),
        provenance: Provenance {
            commit: safe_metadata_string(&object_string(provenance, "commit")?)?,
            toolchain: safe_metadata_string(&object_string(provenance, "toolchain")?)?,
            gpui_revision: safe_metadata_string(&object_string(provenance, "gpui_revision")?)?,
            os: safe_metadata_string(&object_string(provenance, "os")?)?,
            hardware: safe_metadata_string(&object_string(provenance, "hardware")?)?,
            binary_profile: safe_metadata_string(&object_string(provenance, "binary_profile")?)?,
            binary_digest: safe_metadata_string(&object_string(provenance, "binary_digest")?)?,
            cache_state: provenance_cache_state,
        },
        fixture_digest: object_string(fixture, "fixture_digest")?,
        fixture_dimensions,
    })
}

fn safe_metadata_string(value: &str) -> Result<String> {
    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if value.len() > 512 || value.contains('/') || value.contains('\\') {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "performance artifact provenance is not privacy-safe",
        ));
    }
    Ok(value)
}

fn evidence_comparison_key(
    size_report: &SizeReport,
    performance: Option<&PerformanceMetadata>,
) -> EvidenceComparisonKey {
    let provenance = performance.map_or(&size_report.provenance, |metadata| &metadata.provenance);
    EvidenceComparisonKey {
        digest: String::new(),
        size_commit: size_report.provenance.commit.clone(),
        performance_commit: performance.map_or_else(
            || "not_applicable".to_owned(),
            |metadata| metadata.provenance.commit.clone(),
        ),
        os: provenance.os.clone(),
        hardware: provenance.hardware.clone(),
        toolchain: provenance.toolchain.clone(),
        gpui_revision: provenance.gpui_revision.clone(),
        size_binary_profile: size_report.provenance.binary_profile.clone(),
        size_binary_digest: size_report.provenance.binary_digest.clone(),
        performance_binary_profile: performance.map_or_else(
            || "not_applicable".to_owned(),
            |metadata| metadata.provenance.binary_profile.clone(),
        ),
        performance_binary_digest: performance.map_or_else(
            || "not_applicable".to_owned(),
            |metadata| metadata.provenance.binary_digest.clone(),
        ),
        fixture_digest: performance.map_or_else(
            || "not_applicable".to_owned(),
            |metadata| metadata.fixture_digest.clone(),
        ),
        fixture_dimensions: performance.map_or_else(BTreeMap::new, |metadata| {
            metadata.fixture_dimensions.clone()
        }),
    }
}

fn ensure_common_environment(size: &Provenance, performance: &Provenance) -> Result<()> {
    if size.os != performance.os
        || size.hardware != performance.hardware
        || size.toolchain != performance.toolchain
        || size.gpui_revision != performance.gpui_revision
    {
        return Err(failure(
            EXIT_INCOMPATIBLE,
            "size and performance artifacts have different machine or toolchain provenance",
        ));
    }
    Ok(())
}

fn json_object<'a>(
    value: &'a serde_json::Value,
    field: &str,
) -> Result<&'a serde_json::Map<String, serde_json::Value>> {
    value
        .get(field)
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            failure(
                EXIT_INVALID_ARTIFACT,
                format!("performance artifact is missing {field}"),
            )
        })
}

fn json_string(value: &serde_json::Value, field: &str) -> Result<String> {
    value
        .get(field)
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            failure(
                EXIT_INVALID_ARTIFACT,
                format!("performance artifact is missing {field}"),
            )
        })
}

fn json_u32(value: &serde_json::Value, field: &str) -> Result<u32> {
    value
        .get(field)
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| {
            failure(
                EXIT_INVALID_ARTIFACT,
                format!("performance artifact is missing {field}"),
            )
        })
}

fn object_string(
    value: &serde_json::Map<String, serde_json::Value>,
    field: &str,
) -> Result<String> {
    value
        .get(field)
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            failure(
                EXIT_INVALID_ARTIFACT,
                format!("performance artifact is missing provenance {field}"),
            )
        })
}

fn object_string_map(
    value: &serde_json::Map<String, serde_json::Value>,
    field: &str,
) -> Result<BTreeMap<String, String>> {
    let object = value
        .get(field)
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            failure(
                EXIT_INVALID_ARTIFACT,
                format!("performance artifact is missing {field}"),
            )
        })?;
    object
        .iter()
        .map(|(key, value)| {
            let value = value
                .as_str()
                .map(ToOwned::to_owned)
                .or_else(|| value.as_u64().map(|value| value.to_string()))
                .ok_or_else(|| {
                    failure(EXIT_INVALID_ARTIFACT, "performance dimension is not scalar")
                })?;
            Ok((key.clone(), value))
        })
        .collect()
}

fn copy_artifact(source: &Path, destination: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(source).context("could not inspect evidence artifact")?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "evidence artifacts must be regular files",
        ));
    }
    if destination.exists() {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "refusing to overwrite evidence artifact",
        ));
    }
    fs::copy(source, destination).context("could not copy evidence artifact")?;
    fs::File::open(destination)?.sync_all()?;
    Ok(())
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    let metadata = fs::symlink_metadata(path).context("could not inspect report")?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "reports must be regular files",
        ));
    }
    serde_json::from_slice(&fs::read(path).context("could not read report")?)
        .context("could not parse report")
}

#[cfg(test)]
mod tests {
    use super::Measurements;

    #[test]
    fn one_walk_measures_every_nested_component() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let nested = root.path().join("a/c");
        std::fs::create_dir_all(&nested)?;
        std::fs::write(root.path().join("a/b.txt"), "one")?;
        std::fs::write(nested.join("d.txt"), "four")?;

        let mut measured = Measurements::default();
        let whole = measured.measure(root.path())?;
        assert_eq!((whole.bytes, whole.files), (7, 2));
        // The root, `a`, `a/b.txt`, `a/c`, and `a/c/d.txt`.
        assert_eq!(measured.0.len(), 5);
        // A component inside the walked tree is answered from it, and matches a fresh walk.
        let inner = measured.measure(&nested)?;
        assert_eq!(measured.0.len(), 5);
        assert_eq!(inner, Measurements::default().measure(&nested)?);
        Ok(())
    }
}
