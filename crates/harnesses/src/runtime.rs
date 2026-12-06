//! Bounded, read-only runtime metadata observations.
//!
//! Runtime evidence is deliberately opt-in. A caller supplies a small list of metadata files
//! that a Harness spec has identified as version/capability descriptors; this module never searches
//! arbitrary native configuration, invokes a binary, loads a dynamic library, or executes a
//! script. Files are opened read-only, symlinks and executable files are refused, and the
//! caller-supplied limits bound every read.

use std::{
    collections::BTreeMap,
    fmt, fs,
    path::{Component, Path, PathBuf},
};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

#[cfg(unix)]
use rustix::fs::{CWD, Mode, OFlags, openat};

use domain::harness::HarnessId;

use crate::filesystem::inspection::{is_executable, read_at_most, same_file_observation};

pub const DEFAULT_RUNTIME_PROBE_MAX_FILES: usize = 8;
pub const DEFAULT_RUNTIME_PROBE_MAX_BYTES_PER_FILE: u64 = 64 * 1024;
pub const DEFAULT_RUNTIME_PROBE_MAX_TOTAL_BYTES: u64 = 256 * 1024;
const DEFAULT_RUNTIME_PROBE_MAX_VERSION_CHARS: usize = 128;
const DEFAULT_RUNTIME_PROBE_MAX_CAPABILITIES: usize = 32;
const DEFAULT_RUNTIME_PROBE_MAX_CAPABILITY_CHARS: usize = 64;

#[derive(Clone, Copy, Debug, serde::Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimeProbeFormat {
    Json,
    Toml,
    Text,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeProbeSpec {
    relative_path: PathBuf,
    format: RuntimeProbeFormat,
}

impl RuntimeProbeSpec {
    /// Creates a metadata candidate after rejecting absolute and traversing paths.
    ///
    /// The path is retained as a relative path in returned evidence; machine-local absolute
    /// paths are never included in the report.
    pub fn new(
        relative_path: impl Into<PathBuf>,
        format: RuntimeProbeFormat,
    ) -> std::result::Result<Self, RuntimeEvidenceReason> {
        let relative_path = relative_path.into();
        if !is_safe_relative_path(&relative_path) {
            return Err(RuntimeEvidenceReason::InvalidRelativePath);
        }
        Ok(Self {
            relative_path,
            format,
        })
    }

    #[must_use]
    pub fn relative_path(&self) -> &Path {
        &self.relative_path
    }

    #[must_use]
    pub const fn format(&self) -> RuntimeProbeFormat {
        self.format
    }

    pub(crate) fn from_authoritative_descriptor(
        relative_path: &str,
        format: RuntimeProbeFormat,
    ) -> Self {
        let Ok(spec) = Self::new(relative_path, format) else {
            unreachable!("validated spec runtime descriptors must use safe relative paths");
        };
        spec
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RuntimeProbeLimits {
    pub max_files: usize,
    pub max_bytes_per_file: u64,
    pub max_total_bytes: u64,
    pub max_version_chars: usize,
    pub max_capabilities: usize,
    pub max_capability_chars: usize,
}

impl Default for RuntimeProbeLimits {
    fn default() -> Self {
        Self {
            max_files: DEFAULT_RUNTIME_PROBE_MAX_FILES,
            max_bytes_per_file: DEFAULT_RUNTIME_PROBE_MAX_BYTES_PER_FILE,
            max_total_bytes: DEFAULT_RUNTIME_PROBE_MAX_TOTAL_BYTES,
            max_version_chars: DEFAULT_RUNTIME_PROBE_MAX_VERSION_CHARS,
            max_capabilities: DEFAULT_RUNTIME_PROBE_MAX_CAPABILITIES,
            max_capability_chars: DEFAULT_RUNTIME_PROBE_MAX_CAPABILITY_CHARS,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeEvidenceReason {
    ProbeNotRequested,
    RootMissing,
    RootUnavailable,
    MetadataNotFound,
    /// Metadata could not be read after the safety checks.
    MetadataUnreadable,
    MetadataChanged,
    /// The candidate or one of its ancestors was a symlink.
    MetadataSymlink,
    MetadataNotRegularFile,
    MetadataExecutable,
    MetadataTooLarge,
    ProbeBudgetExceeded,
    InvalidMetadata,
    InvalidVersion,
    InvalidCapability,
    VersionNotDeclared,
    CapabilitiesNotDeclared,
    ConflictingVersions,
    InvalidRelativePath,
    NoSafeDescriptorCatalog,
}

impl RuntimeEvidenceReason {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::ProbeNotRequested => "probe-not-requested",
            Self::RootMissing => "root-missing",
            Self::RootUnavailable => "root-unavailable",
            Self::MetadataNotFound => "metadata-not-found",
            Self::MetadataUnreadable => "metadata-unreadable",
            Self::MetadataChanged => "metadata-changed",
            Self::MetadataSymlink => "metadata-symlink",
            Self::MetadataNotRegularFile => "metadata-not-regular-file",
            Self::MetadataExecutable => "metadata-executable",
            Self::MetadataTooLarge => "metadata-too-large",
            Self::ProbeBudgetExceeded => "probe-budget-exceeded",
            Self::InvalidMetadata => "invalid-metadata",
            Self::InvalidVersion => "invalid-version",
            Self::InvalidCapability => "invalid-capability",
            Self::VersionNotDeclared => "version-not-declared",
            Self::CapabilitiesNotDeclared => "capabilities-not-declared",
            Self::ConflictingVersions => "conflicting-versions",
            Self::InvalidRelativePath => "invalid-relative-path",
            Self::NoSafeDescriptorCatalog => "no-safe-descriptor-catalog",
        }
    }
}

impl fmt::Display for RuntimeEvidenceReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeEvidenceSource {
    pub relative_path: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuntimeVersionEvidence {
    Observed {
        version: String,
        source: RuntimeEvidenceSource,
    },
    Unknown {
        /// Why the result is unknown rather than observed.
        reason: RuntimeEvidenceReason,
    },
    Unavailable {
        reason: RuntimeEvidenceReason,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuntimeCapabilitiesEvidence {
    Observed(Vec<RuntimeCapabilityEvidence>),
    Unknown { reason: RuntimeEvidenceReason },
    Unavailable { reason: RuntimeEvidenceReason },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeCapabilityEvidence {
    pub name: String,
    pub source: RuntimeEvidenceSource,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuntimeProbeOutcome {
    Observed {
        version: Option<String>,
        capabilities: Option<Vec<String>>,
    },
    Unknown {
        reason: RuntimeEvidenceReason,
    },
    Unavailable {
        reason: RuntimeEvidenceReason,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeProbeObservation {
    pub source: RuntimeEvidenceSource,
    pub outcome: RuntimeProbeOutcome,
    pub bytes_read: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeProbeReport {
    pub harness: HarnessId,
    pub version: RuntimeVersionEvidence,
    pub capabilities: RuntimeCapabilitiesEvidence,
    pub probes: Vec<RuntimeProbeObservation>,
    pub files_inspected: usize,
    pub bytes_inspected: u64,
    pub truncated: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HarnessRuntimeEvidence {
    NotProbed,
    Probed(RuntimeProbeReport),
}

#[derive(Default)]
struct ParsedMetadata {
    version: Option<String>,
    capabilities: Option<Vec<String>>,
}

#[must_use]
pub fn probe_runtime_evidence(
    harness: HarnessId,
    root: Option<&Path>,
    specs: &[RuntimeProbeSpec],
    limits: RuntimeProbeLimits,
) -> RuntimeProbeReport {
    let Some(root) = root else {
        return unavailable_root_report(harness, RuntimeEvidenceReason::RootMissing);
    };

    match fs::symlink_metadata(root) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => return unavailable_root_report(harness, RuntimeEvidenceReason::RootUnavailable),
        Err(error) => {
            let reason = if error.kind() == std::io::ErrorKind::NotFound {
                RuntimeEvidenceReason::RootMissing
            } else {
                RuntimeEvidenceReason::RootUnavailable
            };
            return unavailable_root_report(harness, reason);
        }
    }

    if specs.is_empty() {
        return no_safe_descriptor_report(harness);
    }

    let mut accumulator = RuntimeProbeAccumulator::default();

    for spec in specs {
        if accumulator.probes.len() >= limits.max_files {
            accumulator.truncated = true;
            break;
        }
        let source = RuntimeEvidenceSource {
            relative_path: spec.relative_path.clone(),
        };
        let candidate = inspect_runtime_candidate(root, spec, accumulator.bytes_inspected, &limits);
        accumulator.record(source, candidate);
        if accumulator.truncated {
            break;
        }
    }
    accumulator.finish(harness)
}

const fn no_safe_descriptor_report(harness: HarnessId) -> RuntimeProbeReport {
    RuntimeProbeReport {
        harness,
        version: RuntimeVersionEvidence::Unknown {
            reason: RuntimeEvidenceReason::NoSafeDescriptorCatalog,
        },
        capabilities: RuntimeCapabilitiesEvidence::Unknown {
            reason: RuntimeEvidenceReason::NoSafeDescriptorCatalog,
        },
        probes: Vec::new(),
        files_inspected: 0,
        bytes_inspected: 0,
        truncated: false,
    }
}

#[derive(Default)]
struct RuntimeProbeAccumulator {
    probes: Vec<RuntimeProbeObservation>,
    files_inspected: usize,
    bytes_inspected: u64,
    successful_metadata: usize,
    first_unknown: Option<RuntimeEvidenceReason>,
    first_unavailable: Option<RuntimeEvidenceReason>,
    versions: BTreeMap<String, RuntimeEvidenceSource>,
    capabilities: BTreeMap<String, RuntimeEvidenceSource>,
    capabilities_declared: bool,
    truncated: bool,
}

impl RuntimeProbeAccumulator {
    fn record(&mut self, source: RuntimeEvidenceSource, candidate: CandidateProbe) {
        let CandidateProbe {
            outcome,
            bytes_read,
            file_inspected,
            truncated,
        } = candidate;
        self.files_inspected = self
            .files_inspected
            .saturating_add(usize::from(file_inspected));
        self.bytes_inspected = self.bytes_inspected.saturating_add(bytes_read);
        self.truncated |= truncated;
        match &outcome {
            RuntimeProbeOutcome::Observed {
                version,
                capabilities,
            } => {
                self.successful_metadata += 1;
                if let Some(version) = version {
                    self.versions.insert(version.clone(), source.clone());
                }
                if let Some(names) = capabilities {
                    self.capabilities_declared = true;
                    for name in names {
                        self.capabilities
                            .entry(name.clone())
                            .or_insert_with(|| source.clone());
                    }
                }
            }
            RuntimeProbeOutcome::Unknown { reason } => {
                self.first_unknown.get_or_insert(*reason);
            }
            RuntimeProbeOutcome::Unavailable { reason } => {
                self.first_unavailable.get_or_insert(*reason);
            }
        }
        self.probes.push(RuntimeProbeObservation {
            source,
            outcome,
            bytes_read,
        });
    }

    fn finish(self, harness: HarnessId) -> RuntimeProbeReport {
        let Self {
            probes,
            files_inspected,
            bytes_inspected,
            successful_metadata,
            first_unknown,
            first_unavailable,
            versions,
            capabilities,
            capabilities_declared,
            truncated,
        } = self;
        let version = match versions.len() {
            0 if first_unavailable.is_some() => RuntimeVersionEvidence::Unavailable {
                reason: first_unavailable.unwrap_or(RuntimeEvidenceReason::MetadataUnreadable),
            },
            0 if successful_metadata > 0 => RuntimeVersionEvidence::Unknown {
                reason: RuntimeEvidenceReason::VersionNotDeclared,
            },
            0 => RuntimeVersionEvidence::Unknown {
                reason: first_unknown.unwrap_or(RuntimeEvidenceReason::MetadataNotFound),
            },
            1 => match versions.into_iter().next() {
                Some((version, source)) => RuntimeVersionEvidence::Observed { version, source },
                None => RuntimeVersionEvidence::Unavailable {
                    reason: RuntimeEvidenceReason::InvalidMetadata,
                },
            },
            _ => RuntimeVersionEvidence::Unavailable {
                reason: RuntimeEvidenceReason::ConflictingVersions,
            },
        };

        let capabilities = if !capabilities.is_empty() || capabilities_declared {
            RuntimeCapabilitiesEvidence::Observed(
                capabilities
                    .into_iter()
                    .map(|(name, source)| RuntimeCapabilityEvidence { name, source })
                    .collect(),
            )
        } else if first_unavailable.is_some() && successful_metadata == 0 {
            RuntimeCapabilitiesEvidence::Unavailable {
                reason: first_unavailable.unwrap_or(RuntimeEvidenceReason::MetadataUnreadable),
            }
        } else if successful_metadata > 0 {
            RuntimeCapabilitiesEvidence::Unknown {
                reason: RuntimeEvidenceReason::CapabilitiesNotDeclared,
            }
        } else {
            RuntimeCapabilitiesEvidence::Unknown {
                reason: first_unknown.unwrap_or(RuntimeEvidenceReason::MetadataNotFound),
            }
        };

        RuntimeProbeReport {
            harness,
            version,
            capabilities,
            probes,
            files_inspected,
            bytes_inspected,
            truncated,
        }
    }
}

struct CandidateProbe {
    outcome: RuntimeProbeOutcome,
    bytes_read: u64,
    file_inspected: bool,
    truncated: bool,
}

impl CandidateProbe {
    const fn rejected(outcome: RuntimeProbeOutcome) -> Self {
        Self {
            outcome,
            bytes_read: 0,
            file_inspected: false,
            truncated: false,
        }
    }
}

fn inspect_runtime_candidate(
    root: &Path,
    spec: &RuntimeProbeSpec,
    bytes_inspected: u64,
    limits: &RuntimeProbeLimits,
) -> CandidateProbe {
    inspect_runtime_candidate_after_validation(root, spec, bytes_inspected, limits, || {})
}

fn inspect_runtime_candidate_after_validation(
    root: &Path,
    spec: &RuntimeProbeSpec,
    bytes_inspected: u64,
    limits: &RuntimeProbeLimits,
    after_validation: impl FnOnce(),
) -> CandidateProbe {
    let metadata = match runtime_metadata(root, &spec.relative_path) {
        Ok(metadata) => metadata,
        Err(RuntimeEvidenceReason::MetadataNotFound) => {
            return CandidateProbe::rejected(unknown(RuntimeEvidenceReason::MetadataNotFound));
        }
        Err(reason) => return CandidateProbe::rejected(unavailable(reason)),
    };
    after_validation();
    let mut file = match open_runtime_file(root, &spec.relative_path) {
        Ok(file) => file,
        Err(reason) => {
            return CandidateProbe::rejected(match runtime_metadata(root, &spec.relative_path) {
                Ok(current) if same_runtime_file(&metadata, &current) => unavailable(reason),
                Ok(_) | Err(_) => unavailable(RuntimeEvidenceReason::MetadataChanged),
            });
        }
    };
    let Ok(opened_metadata) = file.metadata() else {
        return CandidateProbe::rejected(unavailable(RuntimeEvidenceReason::MetadataUnreadable));
    };
    let refusal = if !same_file_observation(&metadata, &opened_metadata) {
        Some(RuntimeEvidenceReason::MetadataChanged)
    } else if !opened_metadata.is_file() {
        Some(RuntimeEvidenceReason::MetadataNotRegularFile)
    } else if is_executable(&opened_metadata) {
        Some(RuntimeEvidenceReason::MetadataExecutable)
    } else if opened_metadata.len() > limits.max_bytes_per_file {
        Some(RuntimeEvidenceReason::MetadataTooLarge)
    } else {
        None
    };
    if let Some(reason) = refusal {
        return CandidateProbe::rejected(unavailable(reason));
    }
    let remaining = limits.max_total_bytes.saturating_sub(bytes_inspected);
    if opened_metadata.len() > remaining {
        return CandidateProbe {
            truncated: true,
            ..CandidateProbe::rejected(unavailable(RuntimeEvidenceReason::ProbeBudgetExceeded))
        };
    }
    match read_bounded(&mut file, limits.max_bytes_per_file) {
        Ok(bytes) => {
            let bytes_read = bytes.len() as u64;
            let outcome = match (file.metadata(), runtime_metadata(root, &spec.relative_path)) {
                (Ok(after_read), Ok(current))
                    if same_file_observation(&opened_metadata, &after_read)
                        && same_file_observation(&opened_metadata, &current) =>
                {
                    match parse_metadata(&bytes, spec.format, limits) {
                        Ok(metadata) => RuntimeProbeOutcome::Observed {
                            version: metadata.version,
                            capabilities: metadata.capabilities,
                        },
                        Err(reason) => unavailable(reason),
                    }
                }
                _ => unavailable(RuntimeEvidenceReason::MetadataChanged),
            };
            CandidateProbe {
                outcome,
                bytes_read,
                file_inspected: true,
                truncated: false,
            }
        }
        Err(reason) => CandidateProbe {
            outcome: unavailable(reason),
            bytes_read: 0,
            file_inspected: true,
            truncated: false,
        },
    }
}

const fn unavailable_root_report(
    harness: HarnessId,
    reason: RuntimeEvidenceReason,
) -> RuntimeProbeReport {
    RuntimeProbeReport {
        harness,
        version: RuntimeVersionEvidence::Unavailable { reason },
        capabilities: RuntimeCapabilitiesEvidence::Unavailable { reason },
        probes: Vec::new(),
        files_inspected: 0,
        bytes_inspected: 0,
        truncated: false,
    }
}

const fn unavailable(reason: RuntimeEvidenceReason) -> RuntimeProbeOutcome {
    RuntimeProbeOutcome::Unavailable { reason }
}

const fn unknown(reason: RuntimeEvidenceReason) -> RuntimeProbeOutcome {
    RuntimeProbeOutcome::Unknown { reason }
}

fn is_safe_relative_path(path: &Path) -> bool {
    if path.as_os_str().is_empty() || path.is_absolute() || path.to_string_lossy().contains('\\') {
        return false;
    }
    path.components()
        .all(|component| matches!(component, Component::Normal(name) if !name.is_empty()))
}

fn runtime_metadata(
    root: &Path,
    relative_path: &Path,
) -> std::result::Result<fs::Metadata, RuntimeEvidenceReason> {
    let mut cursor = root.to_path_buf();
    let mut components = relative_path.components().peekable();
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(RuntimeEvidenceReason::InvalidRelativePath);
        };
        cursor.push(name);
        let metadata = match fs::symlink_metadata(&cursor) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(RuntimeEvidenceReason::MetadataNotFound);
            }
            Err(_) => return Err(RuntimeEvidenceReason::MetadataUnreadable),
        };
        if metadata.file_type().is_symlink() {
            return Err(RuntimeEvidenceReason::MetadataSymlink);
        }
        if components.peek().is_some() && !metadata.is_dir() {
            return Err(RuntimeEvidenceReason::MetadataNotRegularFile);
        }
        if components.peek().is_none() {
            return Ok(metadata);
        }
    }
    Err(RuntimeEvidenceReason::InvalidRelativePath)
}

#[cfg(unix)]
fn same_runtime_file(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    left.dev() == right.dev() && left.ino() == right.ino()
}

#[cfg(not(unix))]
fn same_runtime_file(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    left.file_type() == right.file_type()
        && left.len() == right.len()
        && left.modified().ok() == right.modified().ok()
}

fn read_bounded(
    file: &mut fs::File,
    maximum: u64,
) -> std::result::Result<Vec<u8>, RuntimeEvidenceReason> {
    let bytes =
        read_at_most(file, maximum, 0).map_err(|_| RuntimeEvidenceReason::MetadataUnreadable)?;
    if bytes.len() as u64 > maximum {
        return Err(RuntimeEvidenceReason::MetadataTooLarge);
    }
    Ok(bytes)
}

#[cfg(unix)]
fn open_runtime_file(
    root: &Path,
    relative_path: &Path,
) -> std::result::Result<fs::File, RuntimeEvidenceReason> {
    let directory_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let mut directory = openat(CWD, root, directory_flags, Mode::empty())
        .map_err(|_| RuntimeEvidenceReason::MetadataUnreadable)?;
    let mut components = relative_path.components();
    let Some(Component::Normal(file_name)) = components.next_back() else {
        return Err(RuntimeEvidenceReason::InvalidRelativePath);
    };
    for component in components {
        let Component::Normal(name) = component else {
            return Err(RuntimeEvidenceReason::InvalidRelativePath);
        };
        directory = openat(&directory, name, directory_flags, Mode::empty())
            .map_err(|_| RuntimeEvidenceReason::MetadataUnreadable)?;
    }
    openat(
        &directory,
        file_name,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map(fs::File::from)
    .map_err(|_| RuntimeEvidenceReason::MetadataUnreadable)
}

#[cfg(not(unix))]
fn open_runtime_file(
    root: &Path,
    relative_path: &Path,
) -> std::result::Result<fs::File, RuntimeEvidenceReason> {
    fs::File::open(root.join(relative_path)).map_err(|_| RuntimeEvidenceReason::MetadataUnreadable)
}

fn parse_metadata(
    bytes: &[u8],
    format: RuntimeProbeFormat,
    limits: &RuntimeProbeLimits,
) -> std::result::Result<ParsedMetadata, RuntimeEvidenceReason> {
    match format {
        RuntimeProbeFormat::Json => {
            let value = serde_json::from_slice::<serde_json::Value>(bytes)
                .map_err(|_| RuntimeEvidenceReason::InvalidMetadata)?;
            let object = value
                .as_object()
                .ok_or(RuntimeEvidenceReason::InvalidMetadata)?;
            let version = match object.get("version") {
                None => None,
                Some(serde_json::Value::String(value)) => Some(normalize_value(
                    value,
                    limits.max_version_chars,
                    RuntimeEvidenceReason::InvalidVersion,
                )?),
                Some(_) => return Err(RuntimeEvidenceReason::InvalidVersion),
            };
            let capabilities = match object.get("capabilities") {
                None => None,
                Some(serde_json::Value::Array(values)) => {
                    Some(parse_json_capabilities(values, limits)?)
                }
                Some(_) => return Err(RuntimeEvidenceReason::InvalidCapability),
            };
            Ok(ParsedMetadata {
                version,
                capabilities,
            })
        }
        RuntimeProbeFormat::Toml => {
            let text =
                std::str::from_utf8(bytes).map_err(|_| RuntimeEvidenceReason::InvalidMetadata)?;
            let value = text
                .parse::<toml::Value>()
                .map_err(|_| RuntimeEvidenceReason::InvalidMetadata)?;
            let table = value
                .as_table()
                .ok_or(RuntimeEvidenceReason::InvalidMetadata)?;
            let version = match table.get("version") {
                None => None,
                Some(toml::Value::String(value)) => Some(normalize_value(
                    value,
                    limits.max_version_chars,
                    RuntimeEvidenceReason::InvalidVersion,
                )?),
                Some(_) => return Err(RuntimeEvidenceReason::InvalidVersion),
            };
            let capabilities = match table.get("capabilities") {
                None => None,
                Some(toml::Value::Array(values)) => Some(parse_toml_capabilities(values, limits)?),
                Some(_) => return Err(RuntimeEvidenceReason::InvalidCapability),
            };
            Ok(ParsedMetadata {
                version,
                capabilities,
            })
        }
        RuntimeProbeFormat::Text => {
            let text =
                std::str::from_utf8(bytes).map_err(|_| RuntimeEvidenceReason::InvalidMetadata)?;
            let version = text
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .ok_or(RuntimeEvidenceReason::VersionNotDeclared)?;
            Ok(ParsedMetadata {
                version: Some(normalize_value(
                    version,
                    limits.max_version_chars,
                    RuntimeEvidenceReason::InvalidVersion,
                )?),
                capabilities: None,
            })
        }
    }
}

fn parse_json_capabilities(
    values: &[serde_json::Value],
    limits: &RuntimeProbeLimits,
) -> std::result::Result<Vec<String>, RuntimeEvidenceReason> {
    if values.len() > limits.max_capabilities {
        return Err(RuntimeEvidenceReason::InvalidCapability);
    }
    values
        .iter()
        .map(|value| {
            let value = value
                .as_str()
                .ok_or(RuntimeEvidenceReason::InvalidCapability)?;
            normalize_value(
                value,
                limits.max_capability_chars,
                RuntimeEvidenceReason::InvalidCapability,
            )
        })
        .collect()
}

fn parse_toml_capabilities(
    values: &[toml::Value],
    limits: &RuntimeProbeLimits,
) -> std::result::Result<Vec<String>, RuntimeEvidenceReason> {
    if values.len() > limits.max_capabilities {
        return Err(RuntimeEvidenceReason::InvalidCapability);
    }
    values
        .iter()
        .map(|value| {
            let value = value
                .as_str()
                .ok_or(RuntimeEvidenceReason::InvalidCapability)?;
            normalize_value(
                value,
                limits.max_capability_chars,
                RuntimeEvidenceReason::InvalidCapability,
            )
        })
        .collect()
}

fn normalize_value(
    value: &str,
    maximum: usize,
    invalid_reason: RuntimeEvidenceReason,
) -> std::result::Result<String, RuntimeEvidenceReason> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > maximum || value.chars().any(char::is_control) {
        return Err(invalid_reason);
    }
    Ok(value.to_owned())
}

#[cfg(test)]
mod tests {
    use std::fs;

    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};

    use domain::harness::HarnessId;
    use tempfile::tempdir;

    use super::*;

    fn spec(path: &str, format: RuntimeProbeFormat) -> RuntimeProbeSpec {
        RuntimeProbeSpec::new(path, format)
            .unwrap_or_else(|reason| panic!("fixture path should be safe: {reason}"))
    }

    #[test]
    fn reads_bounded_json_metadata_without_executing_a_script() {
        let root = tempdir().unwrap_or_else(|error| panic!("fixture root: {error}"));
        fs::write(
            root.path().join("version.json"),
            br#"{"version":"1.2.3","capabilities":["skills","agents"]}"#,
        )
        .unwrap_or_else(|error| panic!("metadata: {error}"));
        let marker = root.path().join("executed");
        fs::write(
            root.path().join("helper.sh"),
            format!("#!/bin/sh\ntouch {}\n", marker.display()),
        )
        .unwrap_or_else(|error| panic!("script fixture: {error}"));
        #[cfg(unix)]
        fs::set_permissions(
            root.path().join("helper.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap_or_else(|error| panic!("script permissions: {error}"));

        let report = probe_runtime_evidence(
            HarnessId::Cursor,
            Some(root.path()),
            &[spec("version.json", RuntimeProbeFormat::Json)],
            RuntimeProbeLimits::default(),
        );

        assert_eq!(report.harness, HarnessId::Cursor);
        assert_eq!(report.files_inspected, 1);
        assert_eq!(report.bytes_inspected, 54);
        assert!(!report.truncated);
        assert_eq!(
            report.version,
            RuntimeVersionEvidence::Observed {
                version: "1.2.3".into(),
                source: RuntimeEvidenceSource {
                    relative_path: PathBuf::from("version.json"),
                },
            }
        );
        assert_eq!(
            report.capabilities,
            RuntimeCapabilitiesEvidence::Observed(vec![
                RuntimeCapabilityEvidence {
                    name: "agents".into(),
                    source: RuntimeEvidenceSource {
                        relative_path: PathBuf::from("version.json"),
                    },
                },
                RuntimeCapabilityEvidence {
                    name: "skills".into(),
                    source: RuntimeEvidenceSource {
                        relative_path: PathBuf::from("version.json"),
                    },
                },
            ])
        );
        assert!(
            !marker.exists(),
            "a script must never be executed by a probe"
        );
    }

    #[test]
    fn empty_descriptor_catalog_reports_an_explicit_unknown_reason() {
        let root = tempdir().unwrap_or_else(|error| panic!("fixture root: {error}"));

        let report = probe_runtime_evidence(
            HarnessId::OpenCode,
            Some(root.path()),
            &[],
            RuntimeProbeLimits::default(),
        );

        assert_eq!(report.files_inspected, 0);
        assert_eq!(report.bytes_inspected, 0);
        assert!(!report.truncated);
        assert!(report.probes.is_empty());
        assert_eq!(
            report.version,
            RuntimeVersionEvidence::Unknown {
                reason: RuntimeEvidenceReason::NoSafeDescriptorCatalog,
            }
        );
        assert_eq!(
            report.capabilities,
            RuntimeCapabilitiesEvidence::Unknown {
                reason: RuntimeEvidenceReason::NoSafeDescriptorCatalog,
            }
        );
    }

    #[test]
    fn reports_structured_unknown_and_unavailable_evidence() {
        let root = tempdir().unwrap_or_else(|error| panic!("fixture root: {error}"));
        fs::write(root.path().join("invalid.json"), b"not-json")
            .unwrap_or_else(|error| panic!("invalid metadata: {error}"));
        fs::write(root.path().join("too-large.json"), vec![b'x'; 32])
            .unwrap_or_else(|error| panic!("large metadata: {error}"));

        let missing = probe_runtime_evidence(
            HarnessId::Codex,
            Some(root.path()),
            &[spec("missing.json", RuntimeProbeFormat::Json)],
            RuntimeProbeLimits::default(),
        );
        assert_eq!(
            missing.version,
            RuntimeVersionEvidence::Unknown {
                reason: RuntimeEvidenceReason::MetadataNotFound,
            }
        );
        assert_eq!(
            missing.capabilities,
            RuntimeCapabilitiesEvidence::Unknown {
                reason: RuntimeEvidenceReason::MetadataNotFound,
            }
        );

        let invalid = probe_runtime_evidence(
            HarnessId::Codex,
            Some(root.path()),
            &[spec("invalid.json", RuntimeProbeFormat::Json)],
            RuntimeProbeLimits::default(),
        );
        assert_eq!(
            invalid.version,
            RuntimeVersionEvidence::Unavailable {
                reason: RuntimeEvidenceReason::InvalidMetadata,
            }
        );
        assert!(matches!(
            invalid.probes[0].outcome,
            RuntimeProbeOutcome::Unavailable {
                reason: RuntimeEvidenceReason::InvalidMetadata
            }
        ));

        let too_large = probe_runtime_evidence(
            HarnessId::Codex,
            Some(root.path()),
            &[spec("too-large.json", RuntimeProbeFormat::Json)],
            RuntimeProbeLimits {
                max_bytes_per_file: 4,
                ..RuntimeProbeLimits::default()
            },
        );
        assert_eq!(
            too_large.version,
            RuntimeVersionEvidence::Unavailable {
                reason: RuntimeEvidenceReason::MetadataTooLarge,
            }
        );
    }

    #[test]
    fn refuses_symlinks_traversal_and_budget_overruns() {
        let root = tempdir().unwrap_or_else(|error| panic!("fixture root: {error}"));
        assert_eq!(
            RuntimeProbeSpec::new("../version.json", RuntimeProbeFormat::Json),
            Err(RuntimeEvidenceReason::InvalidRelativePath)
        );
        fs::write(root.path().join("first.json"), br#"{"version":"1.0.0"}"#)
            .unwrap_or_else(|error| panic!("first metadata: {error}"));
        fs::write(root.path().join("second.json"), br#"{"version":"2.0.0"}"#)
            .unwrap_or_else(|error| panic!("second metadata: {error}"));

        let budget = probe_runtime_evidence(
            HarnessId::OpenCode,
            Some(root.path()),
            &[
                spec("first.json", RuntimeProbeFormat::Json),
                spec("second.json", RuntimeProbeFormat::Json),
            ],
            RuntimeProbeLimits {
                max_files: 1,
                ..RuntimeProbeLimits::default()
            },
        );
        assert!(budget.truncated);
        assert_eq!(budget.files_inspected, 1);
        assert_eq!(
            budget.version,
            RuntimeVersionEvidence::Observed {
                version: "1.0.0".into(),
                source: RuntimeEvidenceSource {
                    relative_path: PathBuf::from("first.json"),
                },
            }
        );

        #[cfg(unix)]
        {
            symlink(
                root.path().join("first.json"),
                root.path().join("link.json"),
            )
            .unwrap_or_else(|error| panic!("symlink fixture: {error}"));
            let linked = probe_runtime_evidence(
                HarnessId::OpenCode,
                Some(root.path()),
                &[spec("link.json", RuntimeProbeFormat::Json)],
                RuntimeProbeLimits::default(),
            );
            assert!(matches!(
                linked.probes[0].outcome,
                RuntimeProbeOutcome::Unavailable {
                    reason: RuntimeEvidenceReason::MetadataSymlink
                }
            ));
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_replaced_descriptors_and_symlinked_ancestors() {
        let root = tempdir().unwrap_or_else(|error| panic!("fixture root: {error}"));
        let descriptor = root.path().join("version.json");
        let replacement = root.path().join("replacement.json");
        fs::write(&descriptor, br#"{"version":"1.0.0"}"#)
            .unwrap_or_else(|error| panic!("descriptor: {error}"));
        fs::write(&replacement, br#"{"version":"9.9.9"}"#)
            .unwrap_or_else(|error| panic!("replacement: {error}"));
        let candidate = inspect_runtime_candidate_after_validation(
            root.path(),
            &spec("version.json", RuntimeProbeFormat::Json),
            0,
            &RuntimeProbeLimits::default(),
            || {
                fs::rename(&replacement, &descriptor)
                    .unwrap_or_else(|error| panic!("replace descriptor: {error}"));
            },
        );
        assert!(matches!(
            candidate.outcome,
            RuntimeProbeOutcome::Unavailable {
                reason: RuntimeEvidenceReason::MetadataChanged
            }
        ));
        assert_eq!(candidate.bytes_read, 0);

        let external = tempdir().unwrap_or_else(|error| panic!("external root: {error}"));
        fs::write(
            external.path().join("version.json"),
            br#"{"version":"outside"}"#,
        )
        .unwrap_or_else(|error| panic!("external descriptor: {error}"));
        symlink(external.path(), root.path().join("nested"))
            .unwrap_or_else(|error| panic!("ancestor symlink: {error}"));
        let linked = probe_runtime_evidence(
            HarnessId::ClaudeCode,
            Some(root.path()),
            &[spec("nested/version.json", RuntimeProbeFormat::Json)],
            RuntimeProbeLimits::default(),
        );
        assert!(matches!(
            linked.probes[0].outcome,
            RuntimeProbeOutcome::Unavailable {
                reason: RuntimeEvidenceReason::MetadataSymlink
            }
        ));
    }

    #[test]
    fn missing_root_is_unavailable_without_panicking() {
        let report = probe_runtime_evidence(
            HarnessId::ClaudeCode,
            Some(Path::new("/definitely/missing/kitling-runtime-root")),
            &[spec("version.json", RuntimeProbeFormat::Json)],
            RuntimeProbeLimits::default(),
        );
        assert_eq!(
            report.version,
            RuntimeVersionEvidence::Unavailable {
                reason: RuntimeEvidenceReason::RootMissing,
            }
        );
        assert_eq!(report.files_inspected, 0);
    }
}
