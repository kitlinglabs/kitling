//! Runs the gate steps [`crate::plan`] decides, failing fast, skipping steps the
//! [`GateCache`] says already passed on this tree, and collecting nextest's slowest tests.

use std::{
    env,
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command as ProcessCommand, Stdio},
    time::Instant,
};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::cache::GateCache;
use crate::plan::{Step, StepKind, TestRunner};
use crate::process::{for_each_line, kill_and_reap};
use crate::stamp::Stamp;
use crate::{EXIT_REGRESSION, cargo_command, failure};

/// How many of the slowest tests a test step reports.
const SLOWEST: usize = 10;

/// How one step ended.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    Passed {
        seconds: f64,
    },
    /// Passed earlier on this identical tree.
    Cached,
}

/// One test's wall time, as nextest reported it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TestTime {
    pub test: String,
    pub seconds: f64,
}

/// One step's entry in the report.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StepRecord {
    pub name: String,
    pub command: String,
    #[serde(flatten)]
    pub outcome: Outcome,
    /// The slowest tests (nextest only), slowest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub slowest: Vec<TestTime>,
}

/// Whether `cargo nextest` is installed.
#[must_use]
pub fn detect_runner() -> TestRunner {
    let installed = cargo_command()
        .args(["nextest", "--version"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if installed {
        TestRunner::Nextest
    } else {
        eprintln!(
            "verify: cargo-nextest is not installed; testing with `cargo test` (install it for \
             faster, filterable runs: `cargo install cargo-nextest --locked`)"
        );
        TestRunner::Cargo
    }
}

/// Runs `steps` in `root`, failing fast. A step the cache holds is skipped; a passing one is
/// recorded only while the tree still equals the cache's (`tree` recomputes it). Test steps
/// run with a throwaway `HOME` under `run_dir`, with the toolchain homes pinned first because
/// rustup and cargo default to `$HOME`.
///
/// # Errors
///
/// Returns a [`crate::Failure`] with [`EXIT_REGRESSION`] naming the failed step, or an error
/// when a step cannot be started or the cache cannot be written.
pub fn run(
    root: &Path,
    run_dir: &Path,
    steps: &[Step],
    cache: &mut GateCache,
    tree: &dyn Fn() -> Result<Stamp>,
) -> Result<Vec<StepRecord>> {
    let mut records = Vec::new();
    for step in steps {
        if cache.passed(step) {
            eprintln!("verify: gate {} cached ({})", step.name, step.command());
            records.push(StepRecord {
                name: step.name.clone(),
                command: step.command(),
                outcome: Outcome::Cached,
                slowest: Vec::new(),
            });
            continue;
        }
        eprintln!("verify: gate {}: {}", step.name, step.command());
        let started = Instant::now();
        let (passed, times) = execute(root, run_dir, step)?;
        let seconds = started.elapsed().as_secs_f64();
        if !passed {
            return Err(failure(
                EXIT_REGRESSION,
                format!("gate `{}` failed: {}", step.name, step.hint()),
            ));
        }
        let slowest = slowest(times);
        eprintln!("verify: gate {} passed in {seconds:.1}s", step.name);
        if !slowest.is_empty() {
            eprintln!("verify: slowest tests:");
            for time in &slowest {
                eprintln!("verify:   {:>8.3}s {}", time.seconds, time.test);
            }
        }
        if cache.tree() == Some(&tree()?) {
            cache.record(step)?;
        } else {
            eprintln!(
                "verify: the tree changed during gate {}; not caching it",
                step.name
            );
        }
        records.push(StepRecord {
            name: step.name.clone(),
            command: step.command(),
            outcome: Outcome::Passed { seconds },
            slowest,
        });
    }
    Ok(records)
}

/// Runs one step, returning whether it passed and the test times nextest printed.
fn execute(root: &Path, run_dir: &Path, step: &Step) -> Result<(bool, Vec<TestTime>)> {
    let mut command = cargo_command();
    command
        .args(&step.args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    let StepKind::Test(runner) = step.kind else {
        let status = command
            .status()
            .with_context(|| format!("could not run the {} gate", step.name))?;
        return Ok((status.success(), Vec::new()));
    };
    isolate_home(&mut command, run_dir)?;
    if runner == TestRunner::Cargo {
        let status = command
            .status()
            .with_context(|| format!("could not run the {} gate", step.name))?;
        return Ok((status.success(), Vec::new()));
    }
    // nextest reports each test on stderr; pass it through and keep the times.
    let mut child = command
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("could not run the {} gate", step.name))?;
    let mut times = Vec::new();
    if let Some(stderr) = child.stderr.take() {
        let mut echo = std::io::stderr().lock();
        let read = for_each_line(stderr, |raw, line| {
            // Best effort: a closed stderr must not fail the gate.
            let _ = echo.write_all(raw);
            times.extend(parse_nextest_line(line));
        });
        if let Err(error) = read {
            kill_and_reap(&mut child);
            return Err(error).context("could not read nextest's output");
        }
    }
    let status = child.wait().context("could not wait for nextest")?;
    Ok((status.success(), times))
}

/// Points `HOME` at a fresh directory inside the run directory, pinning `CARGO_HOME` and
/// `RUSTUP_HOME` to the real ones first.
fn isolate_home(command: &mut ProcessCommand, run_dir: &Path) -> Result<()> {
    let real_home = env::var_os("HOME").map(PathBuf::from);
    let toolchain_home = |variable: &str, default: &str| {
        env::var_os(variable)
            .map(PathBuf::from)
            .or_else(|| real_home.as_ref().map(|home| home.join(default)))
    };
    if let Some(cargo_home) = toolchain_home("CARGO_HOME", ".cargo") {
        command.env("CARGO_HOME", cargo_home);
    }
    if let Some(rustup_home) = toolchain_home("RUSTUP_HOME", ".rustup") {
        command.env("RUSTUP_HOME", rustup_home);
    }
    let test_home = run_dir.join("test-home");
    std::fs::create_dir_all(&test_home)
        .with_context(|| format!("could not create {}", test_home.display()))?;
    command.env("HOME", &test_home);
    Ok(())
}

/// A test's time from one nextest status line, such as
/// `        PASS [   1.234s] (  3/120) kitling::bin/kitling-desktop presentation::a::tests::b`.
fn parse_nextest_line(line: &str) -> Option<TestTime> {
    let line = line.trim_start();
    let (status, rest) = line.split_once(' ')?;
    if !matches!(
        status,
        "PASS" | "FAIL" | "LEAK" | "SIGSEGV" | "SIGABRT" | "TIMEOUT"
    ) {
        return None;
    }
    let rest = rest.trim_start().strip_prefix('[')?;
    let (duration, rest) = rest.split_once(']')?;
    let seconds: f64 = duration.trim().strip_suffix('s')?.parse().ok()?;
    let mut test = rest.trim_start();
    if let Some(counted) = test.strip_prefix('(') {
        test = counted.split_once(')')?.1.trim_start();
    }
    (!test.is_empty()).then(|| TestTime {
        test: test.to_owned(),
        seconds,
    })
}

/// The [`SLOWEST`] longest times, slowest first.
fn slowest(mut times: Vec<TestTime>) -> Vec<TestTime> {
    times.sort_by(|left, right| right.seconds.total_cmp(&left.seconds));
    times.truncate(SLOWEST);
    times
}

#[cfg(test)]
mod tests {
    use super::{TestTime, parse_nextest_line, slowest};

    #[test]
    fn reads_test_times_from_nextest_status_lines() {
        let time = |test: &str, seconds| {
            Some(TestTime {
                test: test.to_owned(),
                seconds,
            })
        };
        assert_eq!(
            parse_nextest_line(
                "        PASS [   1.234s] (  3/120) kitling::bin/kitling-desktop presentation::a::b"
            ),
            time("kitling::bin/kitling-desktop presentation::a::b", 1.234)
        );
        assert_eq!(
            parse_nextest_line("        FAIL [  12.500s] storage store::tests::opens"),
            time("storage store::tests::opens", 12.5)
        );
        for line in [
            "        SLOW [> 60.000s] kitling presentation::slow",
            "     Summary [  80.1s] 120 tests run: 120 passed, 0 skipped",
            "    Starting 120 tests across 9 binaries",
            "PASS",
            "",
        ] {
            assert_eq!(parse_nextest_line(line), None, "{line:?}");
        }
    }

    #[test]
    fn keeps_the_ten_slowest_slowest_first() {
        let times = (0..15)
            .map(|index| TestTime {
                test: format!("t{index}"),
                seconds: f64::from(index),
            })
            .collect();
        let kept: Vec<String> = slowest(times).into_iter().map(|time| time.test).collect();
        assert_eq!(
            kept,
            [
                "t14", "t13", "t12", "t11", "t10", "t9", "t8", "t7", "t6", "t5"
            ]
        );
    }
}
