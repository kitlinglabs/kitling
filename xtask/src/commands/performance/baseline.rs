//! Baselines: compare an artifact with one, and promote a successful artifact to one.

use std::{collections::BTreeMap, fs, path::Path};

use anyhow::Result;
use domain::digest::sha256_hex;
use gpui_verify_xtask::write_json_atomic;
use serde::{Deserialize, Serialize};

use super::{
    VerifyOptions,
    artifact::{ARTIFACT_SCHEMA_VERSION, PerformanceArtifact, now, read_artifact},
};
use crate::commands::{EXIT_INCOMPATIBLE, EXIT_INVALID_ARTIFACT, EXIT_REGRESSION, failure};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct MetricComparison {
    name: String,
    baseline_p95: Option<u64>,
    current_p95: Option<u64>,
    status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct ComparisonReport {
    schema_version: u32,
    scenario: String,
    status: String,
    comparisons: Vec<MetricComparison>,
    reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct BaselinePromotion {
    schema_version: u32,
    name: String,
    scenario: String,
    artifact_digest: String,
    promoted_at: String,
}

pub(super) fn verify(options: &VerifyOptions) -> Result<()> {
    let artifact = read_artifact(&options.artifact)?;
    let baseline = read_artifact(&options.baseline)?;
    let report = compare(&artifact, &baseline);
    if options.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}: {}", report.scenario, report.status);
        for comparison in &report.comparisons {
            println!(
                "  {}: baseline_p95={:?} current_p95={:?} status={}",
                comparison.name, comparison.baseline_p95, comparison.current_p95, comparison.status
            );
        }
        if let Some(reason) = &report.reason {
            println!("reason: {reason}");
        }
    }
    match report.status.as_str() {
        "pass" | "improvement" => Ok(()),
        "regression" => Err(failure(EXIT_REGRESSION, "performance regression detected")),
        _ => Err(failure(
            EXIT_INCOMPATIBLE,
            "performance artifacts are incompatible or incomplete",
        )),
    }
}

fn compare(current: &PerformanceArtifact, baseline: &PerformanceArtifact) -> ComparisonReport {
    if current.provenance.os != baseline.provenance.os
        || current.provenance.hardware != baseline.provenance.hardware
        || current.provenance.toolchain != baseline.provenance.toolchain
        || current.provenance.gpui_revision != baseline.provenance.gpui_revision
        || current.provenance.binary_profile != baseline.provenance.binary_profile
    {
        return ComparisonReport {
            schema_version: ARTIFACT_SCHEMA_VERSION,
            scenario: current.scenario.clone(),
            status: "environment_mismatch".to_owned(),
            comparisons: Vec::new(),
            reason: Some(
                "OS, hardware, toolchain, GPUI revision, or binary profile differs".to_owned(),
            ),
        };
    }
    if current.schema_version != baseline.schema_version
        || current.scenario != baseline.scenario
        || current.scenario_version != baseline.scenario_version
        || current.fixture != baseline.fixture
    {
        return ComparisonReport {
            schema_version: ARTIFACT_SCHEMA_VERSION,
            scenario: current.scenario.clone(),
            status: "incompatible".to_owned(),
            comparisons: Vec::new(),
            reason: Some("schema, scenario, version, or fixture dimensions differ".to_owned()),
        };
    }
    let baseline_metrics: BTreeMap<_, _> = baseline
        .metrics
        .iter()
        .map(|metric| (metric.name.as_str(), metric))
        .collect();
    let mut comparisons = Vec::with_capacity(current.metrics.len());
    let mut has_regression = false;
    let mut has_improvement = false;
    for metric in &current.metrics {
        let Some(previous) = baseline_metrics.get(metric.name.as_str()) else {
            comparisons.push(MetricComparison {
                name: metric.name.clone(),
                baseline_p95: None,
                current_p95: Some(metric.p95),
                status: "missing_baseline_metric".to_owned(),
            });
            continue;
        };
        let status = if u128::from(metric.p95).saturating_mul(100)
            > u128::from(previous.p95).saturating_mul(105)
        {
            has_regression = true;
            "regression"
        } else if u128::from(previous.p95).saturating_mul(100)
            > u128::from(metric.p95).saturating_mul(105)
        {
            has_improvement = true;
            "improvement"
        } else {
            "within_noise"
        };
        comparisons.push(MetricComparison {
            name: metric.name.clone(),
            baseline_p95: Some(previous.p95),
            current_p95: Some(metric.p95),
            status: status.to_owned(),
        });
    }
    if comparisons.is_empty()
        || comparisons
            .iter()
            .any(|comparison| comparison.baseline_p95.is_none())
    {
        return ComparisonReport {
            schema_version: ARTIFACT_SCHEMA_VERSION,
            scenario: current.scenario.clone(),
            status: "missing_metric".to_owned(),
            comparisons,
            reason: Some("both artifacts need the same named metrics".to_owned()),
        };
    }
    ComparisonReport {
        schema_version: ARTIFACT_SCHEMA_VERSION,
        scenario: current.scenario.clone(),
        status: if has_regression {
            "regression".to_owned()
        } else if has_improvement {
            "improvement".to_owned()
        } else {
            "pass".to_owned()
        },
        comparisons,
        reason: None,
    }
}

pub(super) fn promote_baseline(path: &Path, name: &str) -> Result<()> {
    let artifact = read_artifact(path)?;
    if artifact.status != "ok" {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "only successful artifacts can be promoted",
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| failure(EXIT_INVALID_ARTIFACT, "artifact path has no parent"))?;
    let directory = parent.join("baselines");
    fs::create_dir_all(&directory)?;
    let target = directory.join(format!("{name}.json"));
    if target.exists() {
        return Err(failure(EXIT_INVALID_ARTIFACT, "baseline already exists"));
    }
    let bytes = fs::read(path)?;
    let digest = sha256_hex(&bytes);
    fs::write(&target, bytes)?;
    let promotion = BaselinePromotion {
        schema_version: ARTIFACT_SCHEMA_VERSION,
        name: name.to_owned(),
        scenario: artifact.scenario,
        artifact_digest: digest,
        promoted_at: now(),
    };
    write_json_atomic(&directory.join(format!("{name}.manifest.json")), &promotion)?;
    println!("baseline promoted: {name}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::performance::artifact::{FixtureInfo, test_artifact};

    #[test]
    fn comparison_marks_dimension_mismatch_incompatible() {
        let mut current = FixtureInfo {
            manifest_name: "small".to_owned(),
            manifest_file: "small.json".to_owned(),
            manifest_digest: "a".repeat(64),
            fixture_digest: "a".repeat(64),
            dimensions: BTreeMap::new(),
            cache_state: "warm_fs".to_owned(),
        };
        let baseline = current.clone();
        current.fixture_digest = "b".repeat(64);
        assert_eq!(
            compare(&test_artifact(current), &test_artifact(baseline)).status,
            "incompatible"
        );
    }
}
