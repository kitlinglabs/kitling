//! Fixtures shared by the activity collector tests.

use super::{
    ActivityConfidence, ActivityDetectionMethod, ActivityLimits, ActivityReport, ActivityResource,
    TranscriptFormat, observe_activity_page,
};
use crate::error::{HarnessError, Result};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

pub(super) fn io(path: &Path) -> impl FnOnce(std::io::Error) -> HarnessError + '_ {
    move |source| HarnessError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Milliseconds since the epoch of an RFC 3339 time, as events report it.
pub(super) fn millis(time: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(time)
        .unwrap_or_else(|error| panic!("{time}: {error}"))
        .timestamp_millis()
}

pub(super) fn temporary() -> Result<tempfile::TempDir> {
    tempfile::tempdir().map_err(io(Path::new("activity-test")))
}

/// One JSON record per line, every line terminated.
pub(super) fn lines(records: &[Value]) -> String {
    let mut content = String::new();
    for record in records {
        content.push_str(&record.to_string());
        content.push('\n');
    }
    content
}

/// Writes `records` as a newline-terminated JSONL file at `root/relative`.
pub(super) fn write_jsonl(root: &Path, relative: &str, records: &[Value]) -> Result<()> {
    let path = root.join(relative);
    let parent = path
        .parent()
        .ok_or_else(|| HarnessError::InvalidRoot(path.clone()))?;
    fs::create_dir_all(parent).map_err(io(parent))?;
    fs::write(&path, lines(records)).map_err(io(&path))
}

/// Observes the first page of `format` transcripts under `root` with the default limits.
pub(super) fn observe(
    format: TranscriptFormat,
    root: &Path,
    resources: &[ActivityResource],
    since_ms: Option<i64>,
) -> Result<ActivityReport> {
    observe_activity_page(
        format,
        root,
        resources,
        since_ms,
        None,
        &[],
        ActivityLimits::default(),
    )
}

/// Each event's resource, confidence and detection method, in report order.
pub(super) fn events(
    report: &ActivityReport,
) -> Vec<(&str, ActivityConfidence, ActivityDetectionMethod)> {
    report
        .events
        .iter()
        .map(|event| {
            (
                event.resource_key.as_str(),
                event.confidence,
                event.detection_method,
            )
        })
        .collect()
}

impl ActivityResource {
    /// A resource matched by exact native paths.
    pub(super) fn paths(
        resource_key: &str,
        paths: impl IntoIterator<Item = impl Into<PathBuf>>,
    ) -> Self {
        Self {
            resource_key: resource_key.to_owned(),
            native_paths: paths.into_iter().map(Into::into).collect(),
            ..Self::default()
        }
    }

    /// A skill matched by its directory and its `SKILL.md`.
    pub(super) fn skill_dir(resource_key: &str, directory: &Path) -> Self {
        Self::paths(
            resource_key,
            [directory.to_path_buf(), directory.join("SKILL.md")],
        )
    }
}
