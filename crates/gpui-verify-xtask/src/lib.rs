//! The `cargo xtask verify` orchestrator for apps verified with `gpui-verify`: gates, a
//! sandboxed run of the app's `verify` runner, visual baselines, a report, and the stamp a
//! coding agent's Stop hook checks.
//!
//! An app's own xtask describes itself once in a [`config::Config`] and calls [`run`] (for
//! `cargo xtask verify`) and [`check_stamp`] (for the hidden `cargo xtask verify-stamp` the
//! Stop hook runs), flattening [`VerifyOptions`] and [`StampOptions`] into its command line.
//! Errors carry the exit code to leave with: read it with [`exit_code`].

mod baseline;
mod cache;
mod checks;
pub mod config;
mod disk;
pub mod gate;
mod plan;
mod process;
mod retention;
pub mod runner;
mod scope;
mod selection;
mod stamp;
mod support;
mod workspace;

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command as ProcessCommand, Stdio},
};

use anyhow::{Context, Result};
use chrono::Utc;
use clap::Args;
use serde::Serialize;

use crate::config::Config;
pub use crate::support::{write_json_atomic, write_json_replacing};
use baseline::{BaselineEntry, BaselineStatus};
use cache::{CacheMode, GateCache};
use checks::StepRecord;
use plan::GateLevel;
use runner::{ScenarioResult, Status, Summary};
use scope::Scope;
use selection::Selection;
use stamp::StampScope;
use workspace::Workspace;

/// Exit code for a bad command line or a refused sandbox.
pub const EXIT_USAGE: u8 = 2;
/// Exit code when a scenario failed, a baseline regressed, or a gate failed.
pub const EXIT_REGRESSION: u8 = 4;
/// Exit code when a report or baseline file cannot be written as required.
pub const EXIT_INVALID_ARTIFACT: u8 = 6;
/// Exit code when a scenario, or the runner itself, could not run.
pub const EXIT_RUNTIME: u8 = 7;

/// An error that names the process exit code to leave with.
#[derive(Debug)]
pub struct Failure {
    pub code: u8,
    pub message: String,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

/// A [`Failure`] as an `anyhow` error.
pub fn failure(code: u8, message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(Failure {
        code,
        message: message.into(),
    })
}

/// The exit code `error` asks for, when it is (or wraps) a [`Failure`].
#[must_use]
pub fn exit_code(error: &anyhow::Error) -> Option<i32> {
    error
        .downcast_ref::<Failure>()
        .map(|failure| i32::from(failure.code))
}

/// Options for `cargo xtask verify`.
#[derive(Debug, Args)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent CLI switches; the command maps them to enums such as `Shots`"
)]
pub struct VerifyOptions {
    /// Select scenarios, and scope the gates' clippy and tests, from changes against <BASE>
    /// (default `HEAD`, uncommitted and untracked files included).
    #[arg(long, value_name = "BASE", num_args = 0..=1, require_equals = true, default_missing_value = "HEAD")]
    pub changed: Option<String>,
    /// Check the whole workspace (clippy on every target and the plain build, every test) and
    /// run every scenario: for CI and before merging. The default gates check only what the
    /// change reaches.
    #[arg(long, conflicts_with_all = ["changed", "scenarios", "adhoc", "skip_gates"])]
    pub full: bool,
    /// Scenario id glob; repeatable. `*` matches any run of characters.
    #[arg(long = "scenario", value_name = "GLOB")]
    pub scenarios: Vec<String>,
    /// Run one scenario read from a JSON file instead of the registry.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["changed", "scenarios"])]
    pub adhoc: Option<PathBuf>,
    /// Replace the visual baselines with this run's shots.
    #[arg(long, conflicts_with_all = ["no_shots", "adhoc"])]
    pub update_baselines: bool,
    /// Semantic checks only; no screenshots or baseline comparison.
    #[arg(long)]
    pub no_shots: bool,
    /// Skip fmt, clippy, and tests while iterating on one scenario. Such a run never records
    /// `last-pass`.
    #[arg(long)]
    pub skip_gates: bool,
    /// Re-run every gate step even when it already passed on this identical tree.
    #[arg(long)]
    pub no_cache: bool,
    /// Print the report JSON to stdout.
    #[arg(long)]
    pub json: bool,
}

/// Options for the hidden `cargo xtask verify-stamp`. Exactly one mode is required.
#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
pub struct StampOptions {
    /// Exit 0 when `target/verify/last-pass` matches the current tree, 1 otherwise.
    #[arg(long)]
    pub check: bool,
    /// The Stop hook: exit 0 to allow stopping, 2 to block with the reason on stderr.
    #[arg(long)]
    pub gate: bool,
}

/// What `cargo xtask verify-stamp` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StampMode {
    Check,
    Gate,
}

impl StampOptions {
    /// The selected mode; clap guarantees exactly one flag.
    #[must_use]
    pub const fn mode(&self) -> StampMode {
        if self.gate {
            StampMode::Gate
        } else {
            StampMode::Check
        }
    }
}

/// Whether the runner captures screenshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shots {
    Capture,
    Skip,
}

/// Whether `--update-baselines` was passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BaselineUpdate {
    Requested,
    NotRequested,
}

/// What to do with the baselines after a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BaselinePlan {
    /// Compare shots against the recorded baselines.
    Compare,
    /// Rewrite the baselines from this run's passing shots.
    Update,
    /// `--update-baselines` on a run that failed or errored: compare instead, then exit 4.
    RefuseUpdate { failed: u32, errored: u32 },
}

/// The run's overall outcome, which picks the exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Pass,
    /// A scenario failed or a baseline regressed (exit 4).
    Regression,
    /// A scenario could not run (exit 7).
    Runtime,
}

/// Whether the gates ran, and at which level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gates {
    Ran(GateLevel),
    Skipped,
}

/// Whether the selection covers every changed or registered scenario.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Coverage {
    Complete,
    Partial,
}

/// How many frames the runner reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Frames {
    /// No change to a verified path, so no scenario was needed.
    NotSelected,
    Ran(usize),
}

/// Whether to record `last-pass` (and at which scope), and why not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StampDecision {
    Write(StampScope),
    Skip(&'static str),
}

/// The `target/verify/<run-id>/` directory the runner may touch.
struct Sandbox {
    root: PathBuf,
    home: PathBuf,
    /// The data template (`--data-dir`) each frame copies.
    data: PathBuf,
    out: PathBuf,
}

/// The machine-readable verdict at `target/verify/<run-id>/report.json`.
#[derive(Debug, Serialize)]
struct Report {
    schema: &'static str,
    ok: bool,
    run_id: String,
    selection: SelectionReport,
    /// What the gates linted and tested, and why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    gate_scope: Vec<String>,
    /// Each gate step, passed or cached.
    gates: Vec<StepRecord>,
    results: Vec<ScenarioResult>,
    summary: Option<Summary>,
    baselines: Vec<BaselineEntry>,
}

/// Which scenarios the runner was asked for.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SelectionReport {
    None,
    All,
    Globs { globs: Vec<String> },
    Adhoc { file: PathBuf },
}

/// `cargo xtask verify`: runs the selected scenarios in a fresh sandbox and records the verdict.
///
/// It builds the runner, runs the gates (unless skipped), runs the scenarios under
/// `target/verify/<run-id>/`, compares or updates the baselines, writes `report.json`, and
/// stamps `target/verify/last-pass` when the run covered the whole change. `root` is the
/// repository root.
///
/// # Errors
///
/// Returns a [`Failure`] naming the exit code: usage `2`, failed scenario, regressed baseline,
/// or failed gate `4`, unwritable artifact `6`, and a scenario or runner that could not run `7`.
pub fn run(config: &Config, root: &Path, options: &VerifyOptions) -> Result<()> {
    let target = target_dir(root);
    let update = update_mode(options);
    let scope = stamp_scope(config, update);
    let before = stamp::current_excluding(root, config.verified_paths, &scope)?;

    let adhoc = adhoc_file(options)?;
    let changed = changed_paths(root, options.changed.as_deref().unwrap_or("HEAD"))?;
    let derived = match adhoc {
        Some(_) => Selection::None,
        None => derived_selection(config, options, &changed),
    };
    let level = if options.full {
        GateLevel::Full
    } else {
        GateLevel::Changed
    };
    let gates = if options.skip_gates {
        Gates::Skipped
    } else {
        Gates::Ran(level)
    };
    let (run_id, sandbox_root) = start_run_directory(config, root, &target)?;

    // The runner is built and asked for its scenarios before the gates, so a `--scenario` glob
    // that matches nothing fails in seconds rather than after a full gate run.
    let needs_runner =
        adhoc.is_some() || derived != Selection::None || !options.scenarios.is_empty();
    let workspace = if needs_runner || gates != Gates::Skipped {
        let workspace = workspace::read(root)?;
        guard_disk(config, &workspace)?;
        Some(workspace)
    } else {
        None
    };
    let sandbox = if needs_runner {
        let sandbox = create_sandbox(config, root, sandbox_root.clone())?;
        build_runner(config, root)?;
        Some(sandbox)
    } else {
        None
    };
    // The gates and other agents rebuild `target/debug` without the `verify` feature, so
    // the run uses its own copy of the runner, taken straight after it was built.
    let built = target.join("debug").join(config.binary);
    let binary = if needs_runner {
        stage_runner(&built, &sandbox_root)?
    } else {
        built
    };
    let selection = resolve_selection(
        config,
        &binary,
        sandbox.as_ref(),
        adhoc,
        derived,
        &options.scenarios,
    )?;

    let (gate_scope, gate_records) = match (gates, &workspace) {
        (Gates::Ran(level), Some(workspace)) => run_gates(
            config,
            root,
            &sandbox_root,
            level,
            workspace,
            &changed,
            options,
        )?,
        _ => (Vec::new(), Vec::new()),
    };

    let shots = if options.no_shots {
        Shots::Skip
    } else {
        Shots::Capture
    };
    let (results, summary) = run_scenarios(config, &binary, &selection, sandbox.as_ref(), shots)?;
    let frames = if selection == SelectionReport::None {
        Frames::NotSelected
    } else {
        Frames::Ran(results.len())
    };

    let plan = baseline_plan(update, summary.as_ref());
    let baselines = baselines(config, root, plan, &selection, &results, summary.as_ref())?;
    let verdict = verdict(summary.as_ref(), &results, &baselines);
    let report = Report {
        schema: config.schema,
        ok: verdict == Verdict::Pass && !matches!(plan, BaselinePlan::RefuseUpdate { .. }),
        run_id,
        selection,
        gate_scope,
        gates: gate_records,
        results,
        summary,
        baselines,
    };
    let report_path = sandbox_root.join("report.json");
    write_json_atomic(&report_path, &report)?;

    if options.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human(&report, &report_path);
    }

    outcome(plan, verdict, &report_path)?;

    record_pass(config, root, options, gates, frames, &before, &scope)
}

/// Writes `last-pass` when [`stamp_decision`] allows it, or says why not.
fn record_pass(
    config: &Config,
    root: &Path,
    options: &VerifyOptions,
    gates: Gates,
    frames: Frames,
    before: &stamp::Stamp,
    excluded: &[&str],
) -> Result<()> {
    let coverage =
        if options.adhoc.is_none() && (options.changed.is_some() || options.scenarios.is_empty()) {
            Coverage::Complete
        } else {
            Coverage::Partial
        };
    let after = stamp::current_excluding(root, config.verified_paths, excluded)?;
    let shots = if options.no_shots {
        Shots::Skip
    } else {
        Shots::Capture
    };
    match stamp_decision(gates, coverage, frames, shots, before, &after) {
        StampDecision::Write(scope) => {
            let target = target_dir(root);
            stamp::write(
                &target,
                &stamp::current(root, config.verified_paths)?,
                scope,
            )?;
            eprintln!("verify: recorded last-pass ({} gates)", scope_name(scope));
        }
        StampDecision::Skip(reason) => {
            eprintln!("verify: not recording last-pass: {reason}");
        }
    }
    Ok(())
}

/// The selection to run: the `--adhoc` file, or the derived and explicit selection resolved
/// against the scenarios the runner registers. Without a `sandbox` nothing needs the runner.
fn resolve_selection(
    config: &Config,
    binary: &Path,
    sandbox: Option<&Sandbox>,
    adhoc: Option<PathBuf>,
    derived: Selection,
    explicit: &[String],
) -> Result<SelectionReport> {
    Ok(match (adhoc, sandbox) {
        (Some(file), _) => SelectionReport::Adhoc { file },
        (None, None) => SelectionReport::None,
        (None, Some(sandbox)) => {
            let registered = runner::list(config, binary, &sandbox.home, &sandbox.root)?;
            selection::resolve(derived, explicit, &registered)
                .map_err(|unmatched| {
                    failure(
                        EXIT_USAGE,
                        format!(
                            "--scenario {} matches no registered scenario; available: {}",
                            unmatched.globs.join(", "),
                            unmatched.available.join(", ")
                        ),
                    )
                })?
                .into()
        }
    })
}

/// Runs the runner for `selection`, or nothing when no scenario is selected.
fn run_scenarios(
    config: &Config,
    binary: &Path,
    selection: &SelectionReport,
    sandbox: Option<&Sandbox>,
    shots: Shots,
) -> Result<(Vec<ScenarioResult>, Option<Summary>)> {
    let Some(sandbox) = sandbox.filter(|_| *selection != SelectionReport::None) else {
        eprintln!("verify: no change to a verified path; skipping scenarios");
        return Ok((Vec::new(), None));
    };
    let globs = match selection {
        SelectionReport::Globs { globs } => globs.clone(),
        _ => Vec::new(),
    };
    let adhoc = match selection {
        SelectionReport::Adhoc { file } => Some(file.as_path()),
        _ => None,
    };
    let output = runner::run(&runner::Invocation {
        config,
        binary,
        sandbox: &sandbox.root,
        home: &sandbox.home,
        data_dir: &sandbox.data,
        out: &sandbox.out,
        scenarios: &globs,
        adhoc,
        shots,
        frames: runner::Frames::Every,
    })?;
    Ok((output.results, Some(output.summary)))
}

/// The exit for a written report: a refused baseline update exits 4, then an errored frame 7,
/// a failure or regression 4.
fn outcome(plan: BaselinePlan, verdict: Verdict, report_path: &Path) -> Result<()> {
    if let BaselinePlan::RefuseUpdate { failed, errored } = plan {
        return Err(failure(
            EXIT_REGRESSION,
            format!(
                "not updating baselines: {failed} frames failed and {errored} errored; fix them \
                 and rerun --update-baselines (see {})",
                report_path.display()
            ),
        ));
    }
    match verdict {
        Verdict::Pass => Ok(()),
        Verdict::Regression => Err(failure(
            EXIT_REGRESSION,
            format!("verify failed; see {}", report_path.display()),
        )),
        Verdict::Runtime => Err(failure(
            EXIT_RUNTIME,
            format!(
                "a scenario could not run (status `error`); see {}",
                report_path.display()
            ),
        )),
    }
}

const fn update_mode(options: &VerifyOptions) -> BaselineUpdate {
    if options.update_baselines {
        BaselineUpdate::Requested
    } else {
        BaselineUpdate::NotRequested
    }
}

/// The directories whose edits during the run do not stop it from stamping: the baselines
/// `--update-baselines` rewrites, and nothing otherwise.
fn stamp_scope(config: &Config, update: BaselineUpdate) -> Vec<&'static str> {
    match update {
        BaselineUpdate::Requested => vec![config.baseline_dir],
        BaselineUpdate::NotRequested => Vec::new(),
    }
}

/// The run's outcome from the runner's summary, its results, and the baseline comparison. An
/// errored frame outranks failures: the run could not check everything it was asked to.
fn verdict(
    summary: Option<&Summary>,
    results: &[ScenarioResult],
    baselines: &[BaselineEntry],
) -> Verdict {
    let errored = summary.is_some_and(|summary| summary.errored > 0)
        || results.iter().any(|result| result.status == Status::Error);
    let failed = summary.is_some_and(|summary| summary.failed > 0)
        || results.iter().any(|result| result.status == Status::Fail)
        || baselines
            .iter()
            .any(|entry| entry.status == BaselineStatus::Regressed);
    if errored {
        Verdict::Runtime
    } else if failed {
        Verdict::Regression
    } else {
        Verdict::Pass
    }
}

/// Whether the baselines are compared or rewritten. Baselines are rewritten only from a run in
/// which every frame passed.
const fn baseline_plan(update: BaselineUpdate, summary: Option<&Summary>) -> BaselinePlan {
    match (update, summary) {
        (BaselineUpdate::NotRequested, _) => BaselinePlan::Compare,
        (BaselineUpdate::Requested, Some(summary)) if summary.failed > 0 || summary.errored > 0 => {
            BaselinePlan::RefuseUpdate {
                failed: summary.failed,
                errored: summary.errored,
            }
        }
        (BaselineUpdate::Requested, _) => BaselinePlan::Update,
    }
}

/// Decides whether a passing run records `last-pass`: the gates ran, the selection covers the
/// whole change, at least one frame ran unless no scenario was needed, and the tree (outside
/// [`stamp_scope`]) is the one the run started on.
fn stamp_decision(
    gates: Gates,
    coverage: Coverage,
    frames: Frames,
    shots: Shots,
    before: &stamp::Stamp,
    after: &stamp::Stamp,
) -> StampDecision {
    let scope = match gates {
        Gates::Skipped => return StampDecision::Skip("--skip-gates"),
        Gates::Ran(GateLevel::Changed) => StampScope::Changed,
        Gates::Ran(GateLevel::Full) => StampScope::Full,
    };
    if coverage == Coverage::Partial {
        return StampDecision::Skip("the selection does not cover every change");
    }
    if frames == Frames::Ran(0) {
        return StampDecision::Skip("no scenario frame ran");
    }
    if shots == Shots::Skip && matches!(frames, Frames::Ran(_)) {
        return StampDecision::Skip("--no-shots: no screen was rendered or compared");
    }
    if after != before {
        return StampDecision::Skip("the tree changed while verifying");
    }
    StampDecision::Write(scope)
}

const fn scope_name(scope: StampScope) -> &'static str {
    match scope {
        StampScope::Changed => "changed",
        StampScope::Full => "full",
    }
}

/// `cargo xtask verify-stamp`: checks `last-pass` against the tree.
///
/// `--check` succeeds when `last-pass` matches the tree and fails otherwise; `--gate` is a
/// coding agent's Stop hook decision (see [`gate`]): it fails with exit [`EXIT_USAGE`] (block,
/// reason on stderr) while verified paths changed without a passing run.
///
/// # Errors
///
/// Fails as described, or when git cannot be run.
pub fn check_stamp(config: &Config, root: &Path, options: &StampOptions) -> Result<()> {
    let target = target_dir(root);
    let command = config.command;
    match options.mode() {
        StampMode::Check => {
            let current = stamp::current(root, config.verified_paths)?;
            let scope = stamp::matching_scope(&target, &current).ok_or_else(|| {
                anyhow::anyhow!(
                    "changes to verified paths are not covered by a passing `{command}`"
                )
            })?;
            eprintln!(
                "verify-stamp: last-pass covers this tree ({} gates)",
                scope_name(scope)
            );
            Ok(())
        }
        StampMode::Gate => gate_outcome(
            gate::run(root, &target, config.verified_paths)?,
            config.verified_paths,
            command,
        ),
    }
}

/// The `verify-gate` hook binary's entry: records or decides one Claude Code hook `event`.
///
/// The session is the one the JSON `input` names (see [`gate::hook`]). `verified` and `command`
/// are the app's [`Config::verified_paths`] and [`Config::command`], passed on its command line
/// so the binary needs no app crate.
///
/// # Errors
///
/// A blocked stop fails with exit [`EXIT_USAGE`] and the reason; git or file errors fail too.
pub fn run_hook(
    root: &Path,
    verified: &[&str],
    command: &str,
    event: gate::HookEvent,
    input: &gate::HookInput,
) -> Result<()> {
    gate_outcome(
        gate::hook(root, &target_dir(root), verified, event, input)?,
        verified,
        command,
    )
}

fn gate_outcome(decision: gate::Decision, verified: &[&str], command: &str) -> Result<()> {
    match decision {
        gate::Decision::Allow => Ok(()),
        gate::Decision::Block { count } => Err(failure(
            EXIT_USAGE,
            format!(
                "Changes to {paths} are unverified (stop blocked {count} of {max} times on this \
                 tree). Run `{command} --changed` and read the changed shots before finishing. \
                 If verification cannot run here (for example, no GPU), tell the user why \
                 instead of retrying.",
                paths = verified.join(", "),
                max = gate::MAX_BLOCKS
            ),
        )),
        gate::Decision::GiveUp => {
            eprintln!(
                "verify-gate: WARNING: stopping with UNVERIFIED changes after {} blocked stops on \
                 this tree. No passing `{command}` covers it; run `{command} --changed` before \
                 merging.",
                gate::MAX_BLOCKS
            );
            Ok(())
        }
    }
}

fn target_dir(root: &Path) -> PathBuf {
    env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from)
}

/// The canonical `--adhoc` file, when one was given.
fn adhoc_file(options: &VerifyOptions) -> Result<Option<PathBuf>> {
    options
        .adhoc
        .as_ref()
        .map(|adhoc| {
            fs::canonicalize(adhoc).map_err(|error| {
                failure(
                    EXIT_USAGE,
                    format!("cannot read ad hoc scenario {}: {error}", adhoc.display()),
                )
            })
        })
        .transpose()
}

/// The selection implied before explicit `--scenario` globs: from the diff with `--changed`,
/// every scenario with no flag (or `--full`), none when only globs were given.
fn derived_selection(config: &Config, options: &VerifyOptions, changed: &[String]) -> Selection {
    match &options.changed {
        Some(_) => selection::select(&config.selection, changed),
        None if options.scenarios.is_empty() => Selection::All,
        None => Selection::None,
    }
}

impl From<Selection> for SelectionReport {
    fn from(selection: Selection) -> Self {
        match selection {
            Selection::None => Self::None,
            Selection::All => Self::All,
            Selection::Globs(globs) => Self::Globs {
                globs: globs.into_iter().collect(),
            },
        }
    }
}

/// Paths changed against `base`, including uncommitted edits and untracked files.
fn changed_paths(root: &Path, base: &str) -> Result<Vec<String>> {
    let mut paths = git_lines(root, &["diff", "--name-only", base, "--"])
        .map_err(|error| failure(EXIT_USAGE, format!("cannot diff against {base}: {error:#}")))?;
    paths.extend(git_lines(
        root,
        &["ls-files", "--others", "--exclude-standard"],
    )?);
    Ok(paths)
}

fn git_lines(root: &Path, args: &[&str]) -> Result<Vec<String>> {
    let output = ProcessCommand::new("git")
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .context("could not run git")?;
    anyhow::ensure!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

/// `<worktree>-<UTC timestamp>-<pid>`, so parallel worktrees and runs never share a sandbox;
/// `fallback` names a worktree whose folder name is unusable.
fn run_id(root: &Path, fallback: &str) -> String {
    let worktree: String = root
        .file_name()
        .map_or_default(|name| name.to_string_lossy().into_owned())
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    format!(
        "{}-{}-{}",
        if worktree.is_empty() {
            fallback
        } else {
            &worktree
        },
        Utc::now().format("%Y%m%dT%H%M%S%3fZ"),
        std::process::id()
    )
}

/// A `cargo` command without the variables `cargo run` set for xtask itself.
///
/// Build scripts such as ring's declare `rerun-if-env-changed` on `CARGO_PKG_NAME`,
/// `CARGO_MANIFEST_DIR`, and the version parts. Passing xtask's values on would make every
/// build xtask spawns disagree with the same build run from a shell, so each switch between
/// them would rebuild ring and every crate above it.
#[must_use]
pub fn cargo_command() -> ProcessCommand {
    let mut command = ProcessCommand::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    for (name, _) in env::vars_os() {
        if name.to_str().is_some_and(is_cargo_run_variable) {
            command.env_remove(name);
        }
    }
    command
}

/// Whether `cargo run` sets `name` for the program it runs (and cargo itself never reads it).
fn is_cargo_run_variable(name: &str) -> bool {
    name.starts_with("CARGO_PKG_")
        || matches!(
            name,
            "CARGO_MANIFEST_DIR"
                | "CARGO_MANIFEST_PATH"
                | "CARGO_MANIFEST_LINKS"
                | "CARGO_CRATE_NAME"
                | "CARGO_BIN_NAME"
                | "CARGO_PRIMARY_PACKAGE"
        )
}

/// Replaces a changed `Cargo.lock` that differs from `base` only in workspace members' entries
/// with those members' manifests, so it scopes like an edit to them; otherwise leaves it, and
/// it selects the whole workspace.
fn scope_lock_change(root: &Path, base: &str, packages: &[scope::Package], code: &mut Vec<String>) {
    let Some(index) = code.iter().position(|path| path == "Cargo.lock") else {
        return;
    };
    let before = ProcessCommand::new("git")
        .args(["show", &format!("{base}:Cargo.lock")])
        .current_dir(root)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok());
    let after = fs::read_to_string(root.join("Cargo.lock")).ok();
    let Some(names) = before
        .zip(after)
        .and_then(|(before, after)| scope::lock_change_packages(&before, &after))
    else {
        return;
    };
    // A path package outside the workspace (a vendored `[patch]`) must keep the whole scope.
    let manifests: Option<Vec<String>> = names
        .iter()
        .map(|name| {
            packages
                .iter()
                .find(|package| &package.name == name)
                .map(|package| format!("{}Cargo.toml", package.dir))
        })
        .collect();
    if let Some(manifests) = manifests {
        code.remove(index);
        code.extend(manifests);
    }
}

/// Scopes, plans, and runs the gates, returning the scope lines and each step's record.
fn run_gates(
    config: &Config,
    root: &Path,
    run_dir: &Path,
    level: GateLevel,
    workspace: &Workspace,
    changed: &[String],
    options: &VerifyOptions,
) -> Result<(Vec<String>, Vec<StepRecord>)> {
    let scope = match level {
        GateLevel::Full => Scope::Workspace {
            reason: "--full".to_owned(),
        },
        GateLevel::Changed => {
            // Baselines are pixels, not code: rewriting them never needs a test.
            let mut code: Vec<String> = changed
                .iter()
                .filter(|path| !path.starts_with(config.baseline_dir))
                .cloned()
                .collect();
            scope_lock_change(
                root,
                options.changed.as_deref().unwrap_or("HEAD"),
                &workspace.packages,
                &mut code,
            );
            let includes = scope::path_includes(root, &config.tests, &code);
            scope::select(&workspace.packages, &config.tests, &code, &includes)
        }
    };
    let described = scope.describe();
    for line in &described {
        eprintln!("verify: gate scope: {line}");
    }
    let runner = checks::detect_runner();
    let steps = plan::plan(level, &scope, runner, config.checks);
    let tree = || gate_tree(config, root);
    let mode = if options.no_cache {
        CacheMode::Ignore
    } else {
        CacheMode::Use
    };
    let mut cache = GateCache::load(target_dir(root).join(cache::CACHE_FILE), tree()?, mode);
    let records = checks::run(root, run_dir, &steps, &mut cache, &tree)?;
    Ok((described, records))
}

/// The tree the gate cache is keyed by: the whole repository's changes against `HEAD`, minus
/// the baselines (which `--update-baselines` rewrites and no gate reads).
fn gate_tree(config: &Config, root: &Path) -> Result<stamp::Stamp> {
    stamp::current_excluding(root, &["."], &[config.baseline_dir])
}

/// Refuses a cold build on a nearly full volume, and warns before a warm one. Skipped under
/// CI (`CI` set), whose runners always build cold on a disk of their own.
fn guard_disk(config: &Config, workspace: &Workspace) -> Result<()> {
    if env::var_os("CI").is_some_and(|value| !value.is_empty()) {
        return Ok(());
    }
    let build_dir = &workspace.build_dir;
    let state = if build_dir.exists() {
        disk::BuildDir::Warm
    } else {
        disk::BuildDir::Cold
    };
    let free = match disk::free_bytes(build_dir) {
        Ok(free) => free,
        Err(error) => {
            eprintln!("verify: could not check free disk space ({error:#}); building anyway");
            return Ok(());
        }
    };
    let guard = &config.disk;
    match disk::decide(guard, state, free) {
        disk::DiskVerdict::Proceed => Ok(()),
        disk::DiskVerdict::Warn => {
            eprintln!(
                "verify: WARNING: only {} GiB free on the volume holding {} (below {} GiB); \
                 builds may fail. Free space with `cargo clean` in worktrees you no longer use.",
                disk::gib(free),
                build_dir.display(),
                guard.warm_build_min_free_gib
            );
            Ok(())
        }
        disk::DiskVerdict::Refuse => Err(failure(
            EXIT_USAGE,
            format!(
                "refusing a cold build: {dir} does not exist yet, so every dependency compiles \
                 from scratch ({cost}), and only {free} GiB is free on its volume (needs {need} \
                 GiB). Cargo keeps one build directory per workspace path, so each new worktree \
                 pays this again: verify in an existing tree instead, or free space with \
                 `cargo clean` in trees you no longer use or by removing worktrees you have \
                 finished with.",
                dir = build_dir.display(),
                cost = guard.cold_build_cost,
                free = disk::gib(free),
                need = guard.cold_build_min_free_gib,
            ),
        )),
    }
}

/// Names this run, prunes older runs (see [`prune_runs`]), and creates the run's directory under
/// `target/verify`. Returns the run id and the directory.
fn start_run_directory(config: &Config, root: &Path, target: &Path) -> Result<(String, PathBuf)> {
    let run_id = run_id(root, config.binary);
    let verify_dir = target.join("verify");
    prune_runs(
        &verify_dir,
        config.retained_runs,
        config.retained_reports,
        &run_id,
    );
    let sandbox_root = verify_dir.join(&run_id);
    fs::create_dir_all(&sandbox_root)
        .with_context(|| format!("could not create {}", sandbox_root.display()))?;
    Ok((run_id, sandbox_root))
}

/// Prunes the run directories under `verify_dir`: the newest `retained` runs stay whole, older
/// ones up to the newest `reports` keep only their report and shots, and the rest are removed.
/// Both counts include `current` (which does not exist yet). Pruning never fails a run: a
/// directory that cannot be listed, stripped, or removed is reported and left.
fn prune_runs(verify_dir: &Path, retained: usize, reports: usize, current: &str) {
    let entries = match fs::read_dir(verify_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            eprintln!(
                "verify: could not list {} to prune old runs: {error}",
                verify_dir.display()
            );
            return;
        }
    };
    // Only real directories are runs; a file or a symlink with a run's name is left alone.
    let names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    let pruning = retention::plan(
        &names,
        retained.saturating_sub(1),
        reports.saturating_sub(1),
        current,
    );
    let mut stripped = 0_usize;
    for name in &pruning.strip {
        let path = verify_dir.join(name);
        // A run stripped by an earlier start is left as it is and not counted again.
        let result = retention::is_stripped(&path).and_then(|done| {
            if done {
                Ok(false)
            } else {
                retention::strip_run(&path).map(|()| true)
            }
        });
        match result {
            Ok(true) => stripped += 1,
            Ok(false) => {}
            Err(error) => eprintln!(
                "verify: could not strip old run {}: {error}",
                path.display()
            ),
        }
    }
    for name in &pruning.remove {
        let path = verify_dir.join(name);
        if let Err(error) = fs::remove_dir_all(&path) {
            eprintln!(
                "verify: could not remove old run {}: {error}",
                path.display()
            );
        }
    }
    let removed = pruning.remove.len();
    if stripped > 0 || removed > 0 {
        eprintln!(
            "verify: stripped {stripped} old run{} to report and shots, removed {removed} \
             (keeping the newest {retained} whole and {reports} reports)",
            if stripped == 1 { "" } else { "s" },
        );
    }
}

/// Creates `home/`, `data/` (filled by [`Config::prepare_data`]), `out/`, and the marker.
fn create_sandbox(config: &Config, root: &Path, sandbox_root: PathBuf) -> Result<Sandbox> {
    let sandbox = Sandbox {
        home: sandbox_root.join("home"),
        data: sandbox_root.join("data"),
        out: sandbox_root.join("out"),
        root: sandbox_root,
    };
    for directory in [&sandbox.home, &sandbox.data, &sandbox.out] {
        fs::create_dir_all(directory)
            .with_context(|| format!("could not create {}", directory.display()))?;
    }
    (config.prepare_data)(root, &sandbox.data)?;
    fs::write(sandbox.root.join(config.sandbox_marker), b"")
        .context("could not write the sandbox marker")?;
    Ok(sandbox)
}

/// Copies the freshly built runner into the sandbox and returns the copy's path.
///
/// # Errors
///
/// Fails when the runner cannot be copied.
pub fn stage_runner(built: &Path, sandbox_root: &Path) -> Result<PathBuf> {
    let name = built.file_name().map_or_else(
        || "runner".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    let staged = sandbox_root.join(format!("{name}-verify"));
    fs::copy(built, &staged).with_context(|| {
        format!(
            "could not stage the runner {} at {}",
            built.display(),
            staged.display()
        )
    })?;
    Ok(staged)
}

/// The profile a runner is built with: debug for scenarios, release for timings (debug
/// timings mislead).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Debug,
    Release,
}

impl Profile {
    /// The folder under the build directory holding the profile's binaries.
    #[must_use]
    pub const fn directory(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Release => "release",
        }
    }
}

fn build_runner(config: &Config, root: &Path) -> Result<()> {
    build_runner_with(config, root, Profile::Debug).map(drop)
}

/// Builds the runner with `profile` and returns where the build left it (under
/// `target/<profile>`; stage a copy with [`stage_runner`] before another build replaces it).
///
/// # Errors
///
/// Fails when the build fails.
pub fn build_runner_with(config: &Config, root: &Path, profile: Profile) -> Result<PathBuf> {
    eprintln!("verify: building the runner ({})", profile.directory());
    let features = config.features.join(",");
    let mut arguments = vec![
        "build",
        "-p",
        config.package,
        "--locked",
        "--features",
        &features,
    ];
    if profile == Profile::Release {
        arguments.push("--release");
    }
    let status = cargo_command()
        .args(arguments)
        .current_dir(root)
        .stdin(Stdio::null())
        .status()
        .context("could not build the runner")?;
    if status.success() {
        Ok(target_dir(root)
            .join(profile.directory())
            .join(config.binary))
    } else {
        Err(failure(
            EXIT_RUNTIME,
            format!(
                "could not build `{}` with the features {features}",
                config.binary
            ),
        ))
    }
}

fn baselines(
    config: &Config,
    root: &Path,
    plan: BaselinePlan,
    selection: &SelectionReport,
    results: &[ScenarioResult],
    summary: Option<&Summary>,
) -> Result<Vec<BaselineEntry>> {
    let directory = root.join(config.baseline_dir);
    let fingerprint = summary.and_then(|summary| summary.fingerprint.as_deref());
    if plan != BaselinePlan::Update {
        return baseline::compare_all(&directory, results, fingerprint);
    }
    let fingerprint = fingerprint.ok_or_else(|| {
        failure(
            EXIT_RUNTIME,
            "cannot update baselines: the runner reported no fingerprint",
        )
    })?;
    let recorded = baseline::read_manifest(&directory)?;
    let rebaselining = recorded.is_some_and(|manifest| manifest.fingerprint != fingerprint);
    if rebaselining && *selection != SelectionReport::All {
        return Err(failure(
            EXIT_USAGE,
            format!(
                "baselines were recorded on another fingerprint; run `{command} \
                 --update-baselines` without --changed or --scenario to re-record all of them \
                 for {fingerprint}",
                command = config.command
            ),
        ));
    }
    baseline::update_all(&directory, results, fingerprint)
}

fn print_human(report: &Report, report_path: &Path) {
    for result in &report.results {
        if result.status == Status::Pass {
            continue;
        }
        let shot = result.shot.as_ref().map_or_else(
            || "no shot".to_owned(),
            |shot| shot.path.display().to_string(),
        );
        let failures = result
            .failures
            .iter()
            .map(|failure| format!("{} -> {}", failure.expectation, failure.actual))
            .collect::<Vec<_>>()
            .join("; ");
        println!(
            "{:?} {} [{} {}]: {failures} ({shot})",
            result.status, result.scenario, result.theme, result.width
        );
    }
    for entry in &report.baselines {
        if matches!(
            entry.status,
            BaselineStatus::Regressed | BaselineStatus::Missing
        ) {
            let detail = match (entry.differing_pixels, entry.total_pixels, &entry.note) {
                (Some(differing), Some(total), _) => format!("{differing}/{total} pixels differ"),
                (_, _, Some(note)) => note.clone(),
                _ => "no baseline".to_owned(),
            };
            let diff = entry
                .diff
                .as_ref()
                .map_or_else(String::new, |diff| format!(", diff {}", diff.display()));
            println!(
                "baseline {:?} {} [{} {}]: {detail} (shot {}{diff})",
                entry.status,
                entry.scenario,
                entry.theme,
                entry.width,
                entry.shot.display()
            );
        }
    }
    match &report.summary {
        Some(summary) => println!(
            "{} passed, {} failed, {} errored",
            summary.passed, summary.failed, summary.errored
        ),
        None => println!("no scenarios selected"),
    }
    let count = |status| {
        report
            .baselines
            .iter()
            .filter(|entry| entry.status == status)
            .count()
    };
    if !report.baselines.is_empty() {
        println!(
            "baselines: {} match, {} regressed, {} missing, {} skipped, {} updated",
            count(BaselineStatus::Match),
            count(BaselineStatus::Regressed),
            count(BaselineStatus::Missing),
            count(BaselineStatus::Skipped),
            count(BaselineStatus::Updated)
        );
    }
    println!("report: {}", report_path.display());
}

#[cfg(test)]
mod tests {
    use super::{
        BaselinePlan, BaselineUpdate, Coverage, Frames, GateLevel, Gates, StampDecision, StampMode,
        StampScope, Verdict, baseline_plan, prune_runs, run_id, stage_runner, stamp,
        stamp_decision, verdict,
    };
    use super::{StampOptions, VerifyOptions};
    use crate::runner::{ScenarioResult, Status, Summary};
    use clap::{Parser, Subcommand};
    use std::path::Path;

    /// The command line an app's xtask builds from [`VerifyOptions`] and [`StampOptions`].
    #[derive(Debug, Parser)]
    struct Cli {
        #[command(subcommand)]
        command: Command,
    }

    #[derive(Debug, Subcommand)]
    enum Command {
        Verify(VerifyOptions),
        VerifyStamp(StampOptions),
    }

    /// A later `cargo build` (the build gate, or another agent) replaces `target/debug`'s binary
    /// with one built without the `verify` feature; the run must keep using the staged runner.
    #[test]
    fn a_staged_runner_survives_a_rebuild_of_the_target_binary() {
        let target = tempfile::tempdir().unwrap_or_else(|error| panic!("temp target: {error}"));
        let sandbox = tempfile::tempdir().unwrap_or_else(|error| panic!("temp sandbox: {error}"));
        let built = target.path().join("app");
        std::fs::write(&built, b"runner with verify")
            .unwrap_or_else(|error| panic!("write built runner: {error}"));

        let staged = stage_runner(&built, sandbox.path())
            .unwrap_or_else(|error| panic!("stage runner: {error:#}"));
        std::fs::write(&built, b"plain app").unwrap_or_else(|error| panic!("rebuild: {error}"));

        assert!(
            staged.starts_with(sandbox.path()),
            "staged outside the sandbox: {staged:?}"
        );
        let contents =
            std::fs::read(&staged).unwrap_or_else(|error| panic!("read staged runner: {error}"));
        assert_eq!(contents, b"runner with verify");
    }

    /// A run keeps the newest runs (itself included) and never touches the stamp, the gate
    /// cache, or a file named like a run.
    #[test]
    fn a_run_prunes_older_run_directories_and_nothing_else() {
        let verify = tempfile::tempdir().unwrap_or_else(|error| panic!("temp verify: {error}"));
        let directory = |name: &str| {
            std::fs::create_dir_all(verify.path().join(name).join("out"))
                .unwrap_or_else(|error| panic!("create {name}: {error}"));
        };
        let file = |name: &str| {
            std::fs::write(verify.path().join(name), b"{}")
                .unwrap_or_else(|error| panic!("write {name}: {error}"));
        };
        directory("kitling-20261121T100000000Z-1");
        directory("kitling-20261121T110000000Z-2");
        directory("kitling-20261121T120000000Z-3");
        file("kitling-20261120T000000000Z-9");
        file("last-pass");
        file("gates.json");

        prune_runs(verify.path(), 3, 3, "kitling-20261121T130000000Z-4");

        let mut left: Vec<String> = std::fs::read_dir(verify.path())
            .unwrap_or_else(|error| panic!("list verify: {error}"))
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        left.sort_unstable();
        assert_eq!(
            left,
            [
                "gates.json",
                "kitling-20261120T000000000Z-9",
                "kitling-20261121T110000000Z-2",
                "kitling-20261121T120000000Z-3",
                "last-pass",
            ]
        );
    }

    fn summary(failed: u32, errored: u32) -> Summary {
        Summary {
            passed: 1,
            failed,
            errored,
            fingerprint: Some("m3".to_owned()),
        }
    }

    fn result(status: Status) -> ScenarioResult {
        ScenarioResult {
            scenario: "settings/general".to_owned(),
            theme: "dark".to_owned(),
            width: "compact".to_owned(),
            status,
            settled: true,
            failures: Vec::new(),
            a11y_summary: Vec::new(),
            shot: None,
            logs: Vec::new(),
        }
    }

    fn tree(diff: &str) -> stamp::Stamp {
        stamp::Stamp {
            head: "abc".to_owned(),
            diff_sha256: diff.to_owned(),
        }
    }

    #[test]
    fn an_errored_scenario_is_a_runtime_failure() {
        let pass = [result(Status::Pass)];
        assert_eq!(verdict(Some(&summary(0, 0)), &pass, &[]), Verdict::Pass);
        assert_eq!(verdict(None, &[], &[]), Verdict::Pass);
        let failed = [result(Status::Pass), result(Status::Fail)];
        assert_eq!(
            verdict(Some(&summary(1, 0)), &failed, &[]),
            Verdict::Regression
        );
        let errored = [result(Status::Fail), result(Status::Error)];
        assert_eq!(
            verdict(Some(&summary(1, 1)), &errored, &[]),
            Verdict::Runtime
        );
    }

    #[test]
    fn baselines_update_only_from_a_clean_run() {
        assert_eq!(
            baseline_plan(BaselineUpdate::Requested, Some(&summary(0, 0))),
            BaselinePlan::Update
        );
        assert_eq!(
            baseline_plan(BaselineUpdate::Requested, Some(&summary(2, 0))),
            BaselinePlan::RefuseUpdate {
                failed: 2,
                errored: 0
            }
        );
        assert_eq!(
            baseline_plan(BaselineUpdate::Requested, Some(&summary(0, 1))),
            BaselinePlan::RefuseUpdate {
                failed: 0,
                errored: 1
            }
        );
        assert_eq!(
            baseline_plan(BaselineUpdate::NotRequested, Some(&summary(2, 0))),
            BaselinePlan::Compare
        );
    }

    /// The Stop gate trusts `last-pass` to mean the screens were rendered and compared, so a
    /// `--no-shots` run that had scenarios to render must not record it.
    #[test]
    fn a_run_without_shots_is_not_stamped() {
        let same = tree("1");
        let changed = Gates::Ran(GateLevel::Changed);
        assert!(matches!(
            stamp_decision(
                changed,
                Coverage::Complete,
                Frames::Ran(4),
                super::Shots::Skip,
                &same,
                &same
            ),
            StampDecision::Skip(_)
        ));
        assert_eq!(
            stamp_decision(
                changed,
                Coverage::Complete,
                Frames::NotSelected,
                super::Shots::Skip,
                &same,
                &same
            ),
            StampDecision::Write(StampScope::Changed)
        );
    }

    #[test]
    fn only_a_complete_unchanged_run_with_frames_is_stamped() {
        let same = tree("1");
        let decide = |gates, coverage, frames, after: &stamp::Stamp| {
            stamp_decision(gates, coverage, frames, super::Shots::Capture, &same, after)
        };
        let changed = Gates::Ran(GateLevel::Changed);
        assert_eq!(
            decide(changed, Coverage::Complete, Frames::Ran(4), &same),
            StampDecision::Write(StampScope::Changed)
        );
        assert_eq!(
            decide(changed, Coverage::Complete, Frames::NotSelected, &same),
            StampDecision::Write(StampScope::Changed)
        );
        assert_eq!(
            decide(
                Gates::Ran(GateLevel::Full),
                Coverage::Complete,
                Frames::Ran(4),
                &same
            ),
            StampDecision::Write(StampScope::Full)
        );
        assert!(matches!(
            decide(Gates::Skipped, Coverage::Complete, Frames::Ran(4), &same),
            StampDecision::Skip(_)
        ));
        assert!(matches!(
            decide(changed, Coverage::Partial, Frames::Ran(4), &same),
            StampDecision::Skip(_)
        ));
        // An edit outside the baselines while `--update-baselines` ran (the stamps passed in
        // already exclude the baseline directory, so any difference is an unrelated edit).
        assert!(matches!(
            decide(changed, Coverage::Complete, Frames::Ran(4), &tree("2")),
            StampDecision::Skip(_)
        ));
        // Scenarios were selected but no frame ran.
        assert!(matches!(
            decide(changed, Coverage::Complete, Frames::Ran(0), &same),
            StampDecision::Skip(_)
        ));
    }

    #[test]
    fn parses_the_documented_flags() -> anyhow::Result<()> {
        let Command::Verify(options) = Cli::try_parse_from([
            "xtask",
            "verify",
            "--changed",
            "--scenario",
            "resources/*",
            "--scenario",
            "settings/*",
            "--no-shots",
            "--skip-gates",
            "--json",
        ])?
        .command
        else {
            anyhow::bail!("expected verify");
        };
        assert_eq!(options.changed.as_deref(), Some("HEAD"));
        assert_eq!(options.scenarios, ["resources/*", "settings/*"]);
        assert!(options.no_shots && options.skip_gates && options.json);

        let Command::Verify(options) =
            Cli::try_parse_from(["xtask", "verify", "--changed=origin/main"])?.command
        else {
            anyhow::bail!("expected verify");
        };
        assert_eq!(options.changed.as_deref(), Some("origin/main"));
        Ok(())
    }

    #[test]
    fn rejects_conflicting_flags() {
        for arguments in [
            &["xtask", "verify", "--update-baselines", "--no-shots"][..],
            &["xtask", "verify", "--adhoc", "a.json", "--scenario", "x"],
            &["xtask", "verify-stamp"],
        ] {
            assert!(Cli::try_parse_from(arguments).is_err(), "{arguments:?}");
        }
    }

    #[test]
    fn verify_stamp_takes_exactly_one_mode() -> anyhow::Result<()> {
        for (flag, mode) in [("--check", StampMode::Check), ("--gate", StampMode::Gate)] {
            let Command::VerifyStamp(options) =
                Cli::try_parse_from(["xtask", "verify-stamp", flag])?.command
            else {
                anyhow::bail!("expected verify-stamp");
            };
            assert_eq!(options.mode(), mode);
        }
        assert!(Cli::try_parse_from(["xtask", "verify-stamp", "--check", "--gate"]).is_err());
        Ok(())
    }

    #[test]
    fn spawned_cargo_drops_only_the_variables_cargo_run_sets_for_xtask() {
        for name in [
            "CARGO_PKG_NAME",
            "CARGO_PKG_VERSION_MAJOR",
            "CARGO_MANIFEST_DIR",
            "CARGO_MANIFEST_PATH",
            "CARGO_CRATE_NAME",
            "CARGO_BIN_NAME",
            "CARGO_PRIMARY_PACKAGE",
        ] {
            assert!(super::is_cargo_run_variable(name), "{name}");
        }
        for name in [
            "CARGO",
            "CARGO_HOME",
            "CARGO_TARGET_DIR",
            "RUSTUP_HOME",
            "PATH",
        ] {
            assert!(!super::is_cargo_run_variable(name), "{name}");
        }
    }

    #[test]
    fn run_ids_are_path_safe() {
        let id = run_id(Path::new("/work/my tree!"), "app");
        assert!(run_id(Path::new("/"), "app").starts_with("app-"));
        assert!(id.starts_with("my_tree_-"), "{id}");
        assert!(
            id.chars().all(
                |character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
            ),
            "{id}"
        );
    }

    #[test]
    fn full_and_no_cache_parse_and_full_excludes_partial_runs() -> anyhow::Result<()> {
        let Command::Verify(options) =
            Cli::try_parse_from(["xtask", "verify", "--full", "--json", "--no-cache"])?.command
        else {
            anyhow::bail!("expected verify");
        };
        assert!(options.full && options.json && options.no_cache);
        assert!(!options.skip_gates && options.changed.is_none());
        for conflicting in [
            "--changed",
            "--skip-gates",
            "--scenario=x",
            "--adhoc=a.json",
        ] {
            assert!(
                Cli::try_parse_from(["xtask", "verify", "--full", conflicting]).is_err(),
                "{conflicting}"
            );
        }
        assert!(
            Cli::try_parse_from(["xtask", "verify", "--full", "--update-baselines"]).is_ok(),
            "a full run may re-record baselines"
        );
        Ok(())
    }
}
