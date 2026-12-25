//! Splits a run's scenarios over several runner processes.
//!
//! A runner draws its frames one after another on one thread. A shard is one route in one theme:
//! `--scenario '<route>/*'` already runs a route in a process of its own, so a route's scenarios
//! hold without the other routes' frames before them.

use std::{
    num::NonZero,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use anyhow::Result;

use crate::runner::{RunnerOutput, Summary, Theme};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shard {
    pub route: String,
    pub theme: Theme,
    pub scenarios: Vec<String>,
}

/// The shards covering the scenario ids `selected`, longest first so no long one starts last.
pub fn plan(selected: &[String]) -> Vec<Shard> {
    let mut routes: Vec<(&str, Vec<String>)> = Vec::new();
    for id in selected {
        let route = id.split_once('/').map_or(id.as_str(), |(route, _)| route);
        match routes.iter_mut().find(|(name, _)| *name == route) {
            Some((_, scenarios)) => scenarios.push(id.clone()),
            None => routes.push((route, vec![id.clone()])),
        }
    }
    routes.sort_by_key(|(_, scenarios)| std::cmp::Reverse(scenarios.len()));
    routes
        .into_iter()
        .flat_map(|(route, scenarios)| {
            Theme::ALL.map(|theme| Shard {
                route: route.to_owned(),
                theme,
                scenarios: scenarios.clone(),
            })
        })
        .collect()
}

/// Half the cores: on a 12-core M4 Pro 286 frames took 20 s with 4 runners, 17 s with 6, and no
/// less with 8 or 12.
pub fn workers() -> usize {
    thread::available_parallelism()
        .map_or(1, NonZero::get)
        .div_ceil(2)
}

/// Runs every shard with `run`, at most `workers` at a time, and merges their outputs into the
/// one a single runner would have written for `selected`. The first failed shard is the error.
pub fn run(
    shards: &[Shard],
    selected: &[String],
    workers: usize,
    run: impl Fn(&Shard) -> Result<RunnerOutput> + Sync,
) -> Result<RunnerOutput> {
    let next = AtomicUsize::new(0);
    let finished = Mutex::new(Vec::with_capacity(shards.len()));
    thread::scope(|scope| {
        for _ in 0..workers.clamp(1, shards.len().max(1)) {
            scope.spawn(|| {
                while let Some(shard) = shards.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let output = run(shard);
                    finished
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(output);
                }
            });
        }
    });
    let outputs = finished
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner)
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    Ok(merge(outputs, selected))
}

fn merge(outputs: Vec<RunnerOutput>, selected: &[String]) -> RunnerOutput {
    let mut merged = RunnerOutput {
        results: Vec::new(),
        summary: Summary {
            passed: 0,
            failed: 0,
            errored: 0,
            fingerprint: None,
        },
    };
    for output in outputs {
        merged.results.extend(output.results);
        merged.summary.passed += output.summary.passed;
        merged.summary.failed += output.summary.failed;
        merged.summary.errored += output.summary.errored;
        merged.summary.fingerprint = merged.summary.fingerprint.or(output.summary.fingerprint);
    }
    // Stable, so a frame's widths keep the runner's order.
    merged.results.sort_by_key(|result| {
        (
            selected.iter().position(|id| *id == result.scenario),
            Theme::ALL
                .iter()
                .position(|theme| theme.as_str() == result.theme),
        )
    });
    merged
}

#[cfg(test)]
mod tests {
    use super::{Shard, plan, run};
    use crate::runner::{RunnerOutput, ScenarioResult, Status, Summary, Theme};

    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    /// What a runner reports for `shard`: both widths of each scenario, all passing but `fails`.
    fn output(shard: &Shard, fails: &str) -> RunnerOutput {
        let results: Vec<ScenarioResult> = shard
            .scenarios
            .iter()
            .flat_map(|scenario| {
                ["compact", "regular"].map(|width| ScenarioResult {
                    scenario: scenario.clone(),
                    theme: shard.theme.as_str().to_owned(),
                    width: width.to_owned(),
                    status: if scenario == fails {
                        Status::Fail
                    } else {
                        Status::Pass
                    },
                    settled: true,
                    failures: Vec::new(),
                    a11y_summary: Vec::new(),
                    shot: None,
                    logs: Vec::new(),
                })
            })
            .collect();
        let count = |status| {
            u32::try_from(results.iter().filter(|r| r.status == status).count()).unwrap_or(u32::MAX)
        };
        RunnerOutput {
            summary: Summary {
                passed: count(Status::Pass),
                failed: count(Status::Fail),
                errored: 0,
                fingerprint: Some("macos/m4/2x".to_owned()),
            },
            results,
        }
    }

    #[test]
    fn a_route_is_never_split_within_a_theme_and_the_longest_goes_first() {
        let shards: Vec<(String, &str, usize)> =
            plan(&ids(&["agents/a", "skills/a", "skills/b", "agents-two/a"]))
                .into_iter()
                .map(|shard| (shard.route, shard.theme.as_str(), shard.scenarios.len()))
                .collect();
        assert_eq!(
            shards,
            [
                ("skills".to_owned(), "light", 2),
                ("skills".to_owned(), "dark", 2),
                ("agents".to_owned(), "light", 1),
                ("agents".to_owned(), "dark", 1),
                ("agents-two".to_owned(), "light", 1),
                ("agents-two".to_owned(), "dark", 1),
            ]
        );
    }

    #[test]
    fn merged_results_read_as_one_runners() -> anyhow::Result<()> {
        let selected = ids(&["agents/a", "skills/a", "skills/b"]);
        let merged = run(&plan(&selected), &selected, 3, |shard| {
            Ok(output(shard, "skills/a"))
        })?;

        let frames: Vec<String> = merged
            .results
            .iter()
            .map(|result| format!("{} {} {}", result.scenario, result.theme, result.width))
            .collect();
        let expected: Vec<String> = selected
            .iter()
            .flat_map(|id| {
                Theme::ALL.into_iter().flat_map(move |theme| {
                    ["compact", "regular"].map(|width| format!("{id} {} {width}", theme.as_str()))
                })
            })
            .collect();
        assert_eq!(frames, expected);
        assert_eq!(
            merged.summary,
            Summary {
                passed: 8,
                failed: 4,
                errored: 0,
                fingerprint: Some("macos/m4/2x".to_owned()),
            }
        );
        Ok(())
    }

    #[test]
    fn a_shard_that_could_not_run_fails_the_run() {
        let selected = ids(&["agents/a", "skills/a"]);
        let error = run(&plan(&selected), &selected, 2, |shard| {
            if shard.route == "agents" && shard.theme == Theme::Dark {
                anyhow::bail!("runner was killed")
            }
            Ok(output(shard, ""))
        })
        .err()
        .map(|error| error.to_string());
        assert_eq!(error.as_deref(), Some("runner was killed"));
    }
}
