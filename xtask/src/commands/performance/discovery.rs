//! Headless discovery scenarios: native harness traversal timed against a fixture.

use std::{path::PathBuf, time::Instant};

use anyhow::Result;
use domain::discovery::DiscoveryScan;
use harnesses::{
    discovery::{discover_native_resources, refresh_native_resources},
    inventory::HarnessEnvironment,
};

use super::{
    RunOptions,
    artifact::{EventName, EventStatus, Metric, elapsed_nanos, emit_artifact, new_artifact, now},
    fixture::FixtureValidation,
};
use crate::commands::{EXIT_RUNTIME, failure};

const DEFAULT_SAMPLE_COUNT: usize = 30;

fn measure_samples(mut operation: impl FnMut() -> Result<()>) -> Result<Vec<u64>> {
    (0..DEFAULT_SAMPLE_COUNT)
        .map(|_| {
            let started = Instant::now();
            operation()?;
            Ok(elapsed_nanos(started))
        })
        .collect()
}

fn measure_discovery_samples(
    mut operation: impl FnMut() -> Result<usize>,
    expected_count: usize,
) -> Result<Vec<u64>> {
    measure_samples(|| {
        if operation()? != expected_count {
            return Err(failure(
                EXIT_RUNTIME,
                "discovery did not return the fixture resource count",
            ));
        }
        Ok(())
    })
}

fn discovery_metric_name(scenario: &str) -> &'static str {
    match scenario {
        "source-recheck" => "source_recheck",
        "first-observation" => "native_discovery_first_observation",
        _ => "native_discovery",
    }
}

pub(super) fn run_discovery(options: &RunOptions, validation: &FixtureValidation) -> Result<()> {
    let run_started = Instant::now();
    let mut artifact = new_artifact(options, validation)?;
    artifact.push_event(EventName::ScenarioStarted, EventStatus::Started, Some(0));
    let environment = HarnessEnvironment::for_home(&options.fixture);
    // source-recheck refreshes a primed observation with one bundle marked dirty.
    let previous = (options.scenario == "source-recheck")
        .then(|| discover_native_resources(&environment, &[]))
        .transpose()?;
    let hints = previous
        .as_ref()
        .and_then(|scan| scan.candidates.first())
        .and_then(|candidate| candidate.item.locations.first())
        .map(|location| vec![PathBuf::from(&location.logical_path)])
        .unwrap_or_default();
    let observe = || discovery_count(&environment, previous.as_ref(), &hints);
    artifact.push_event(
        EventName::FixtureValidated,
        EventStatus::Completed,
        Some(elapsed_nanos(run_started)),
    );
    let first_observation = options.scenario == "first-observation";
    if !first_observation {
        observe()?;
        artifact.push_event(
            EventName::WarmupCompleted,
            EventStatus::Completed,
            Some(elapsed_nanos(run_started)),
        );
    }
    let samples = measure_discovery_samples(observe, validation.resource_count)?;
    for name in [
        EventName::MeasurementCompleted,
        EventName::ScenarioCompleted,
    ] {
        artifact.push_event(
            name,
            EventStatus::Completed,
            Some(elapsed_nanos(run_started)),
        );
    }
    artifact.metrics.push(metric(
        discovery_metric_name(&options.scenario),
        &samples,
        !first_observation,
    ));
    artifact.finished_at = now();
    emit_artifact(&options.output, &artifact, options.json)
}

/// One discovery pass: a refresh of `previous` when there is one, otherwise a full scan.
fn discovery_count(
    environment: &HarnessEnvironment,
    previous: Option<&DiscoveryScan>,
    hints: &[PathBuf],
) -> Result<usize> {
    let scan = match previous {
        Some(previous) => refresh_native_resources(environment, &[], Some(previous), hints)?,
        None => discover_native_resources(environment, &[])?,
    };
    Ok(scan.candidates.len())
}

fn metric(name: &str, samples: &[u64], warmup_excluded: bool) -> Metric {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let p95_index = sorted
        .len()
        .saturating_mul(95)
        .div_ceil(100)
        .saturating_sub(1);
    Metric {
        name: name.to_owned(),
        unit: "ns".to_owned(),
        samples: sorted.len(),
        minimum: sorted[0],
        median: sorted[sorted.len() / 2],
        p95: sorted[p95_index],
        maximum: sorted[sorted.len() - 1],
        sample_policy: if warmup_excluded {
            format!(
                "one warm-up excluded; {} wall-clock samples; setup excluded",
                samples.len()
            )
        } else {
            format!(
                "first observation included; {} wall-clock samples; no discovery warm-up",
                samples.len()
            )
        },
    }
}
