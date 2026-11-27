//! What the orchestrator needs to know about one app: how to build its runner, where its
//! baselines live, which paths it verifies, and how changed paths map to scenarios.

use std::{path::Path, time::Duration};

/// One app's verification setup, written once in the app's own xtask.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// The package whose binary hosts the runner (`cargo build -p <package>`).
    pub package: &'static str,
    /// The features that build the runner into it, such as `["verify"]`.
    pub features: &'static [&'static str],
    /// The binary's name under `target/debug`.
    pub binary: &'static str,
    /// The schema the runner's lines carry, as `gpui_verify::app::RunnerIdentity::schema`.
    pub schema: &'static str,
    /// The sandbox variable and marker, as `gpui_verify::sandbox::SandboxPolicy`.
    pub sandbox_env: &'static str,
    pub sandbox_marker: &'static str,
    /// Visual baselines, relative to the repository root.
    pub baseline_dir: &'static str,
    /// The paths whose changes need verification (the stamp and the Stop gate cover these).
    pub verified_paths: &'static [&'static str],
    /// How changed paths select scenarios.
    pub selection: SelectionRules,
    /// How changed paths scope the default gate's clippy and test steps.
    pub tests: TestRules,
    /// App-specific checks every gate runs after formatting and before clippy, such as an
    /// architecture check. Each is `cargo <args>`; keep them fast, since every level runs them.
    pub checks: &'static [Check],
    /// Free space required before building.
    pub disk: DiskGuard,
    /// How many run directories `target/verify` keeps whole, the starting run's included. Each
    /// holds its own copy of the runner, so before it starts a run strips older ones to their
    /// `report.json` and `out/`.
    pub retained_runs: usize,
    /// How many runs keep at least their `report.json` and `out/`, the starting run's included;
    /// a run removes older ones entirely before it starts. At least
    /// [`Config::retained_runs`]; a smaller value strips nothing.
    pub retained_reports: usize,
    /// How long the runner may take before it is killed and the run fails, so a runner stuck on
    /// its foreground thread can't hang verification or the agent Stop gate.
    pub runner_timeout: Duration,
    /// Fills `data_dir` (inside the sandbox) with the data template the runner's frames copy:
    /// a fixture database, sample files, or nothing. `root` is the repository root.
    pub prepare_data: fn(root: &Path, data_dir: &Path) -> anyhow::Result<()>,
    /// How a person or agent runs verification, for messages: `cargo xtask verify`.
    pub command: &'static str,
}

/// One app-specific gate step: `cargo <args>`.
#[derive(Clone, Copy, Debug)]
pub struct Check {
    /// The step's name in logs and the report, such as `arch`.
    pub name: &'static str,
    /// The cargo arguments, such as `["xtask", "arch"]`.
    pub args: &'static [&'static str],
    /// What to do when it fails.
    pub hint: &'static str,
}

/// How a changed path selects scenarios.
///
/// A path under [`SelectionRules::routes_dir`] (which may lie in a shared directory) in a
/// directory listed in [`SelectionRules::route_prefixes`] selects that prefix's scenarios; any
/// other path under [`SelectionRules::app_dir`], or under one of
/// [`SelectionRules::shared_dirs`], selects every scenario; anything else selects none.
#[derive(Clone, Copy, Debug)]
pub struct SelectionRules {
    /// The app's directory, such as `apps/desktop/`.
    pub app_dir: &'static str,
    /// Libraries the app depends on, such as `crates/`: a change there selects everything.
    pub shared_dirs: &'static [&'static str],
    /// The routes' directory, such as `apps/desktop/src/presentation/routes/`.
    pub routes_dir: &'static str,
    /// Route directory names and the scenario id prefix that covers each. A route directory
    /// missing here selects every scenario.
    pub route_prefixes: &'static [(&'static str, &'static str)],
}

/// How changed paths scope the default (fast) gate's clippy and test steps. `--full` ignores
/// these and checks the whole workspace.
#[derive(Clone, Copy, Debug)]
pub struct TestRules {
    /// Repository paths outside every package whose change affects every package, such as
    /// `Cargo.toml`, `Cargo.lock`, `.cargo/`, or vendored `[patch]` sources. A path ending in
    /// `/` is a directory prefix; any other entry names one file.
    pub workspace_wide: &'static [&'static str],
    /// Packages whose own tests can be narrowed to the changed modules.
    pub module_scoped: &'static [ModuleScope],
}

/// One package whose tests are named by module path (`presentation::routes::usage::…`), so a
/// change confined to some modules runs only their tests.
///
/// A changed `.rs` file under [`ModuleScope::source_dir`] selects the tests whose path starts
/// with its module (`src/a/b.rs`, `src/a/b/mod.rs`, a `b_tests.rs` sibling, or a file another
/// file includes with `#[path]`, all map to `a::b`). Any other changed path in the package,
/// or one matching [`ModuleScope::shared`], runs the package's whole suite.
#[derive(Clone, Copy, Debug)]
pub struct ModuleScope {
    /// The package name (`cargo test -p <package>`).
    pub package: &'static str,
    /// The crate root's directory, relative to the repository root: `apps/desktop/src/`.
    pub source_dir: &'static str,
    /// Shared infrastructure, relative to the repository root: a change here runs the
    /// package's whole suite. An entry ending in `/` is a directory prefix; any other entry
    /// names one file.
    pub shared: &'static [&'static str],
    /// Module paths whose tests always run with a scoped selection, such as the scenario
    /// registry tests (`presentation::verify`).
    pub always: &'static [&'static str],
}

/// Free space required on the build directory's volume before building.
#[derive(Clone, Copy, Debug)]
pub struct DiskGuard {
    /// Refuse to start a cold build (no build directory for this workspace path yet) with
    /// less free space than this, in GiB.
    pub cold_build_min_free_gib: u64,
    /// Warn before a warm build with less free space than this, in GiB.
    pub warm_build_min_free_gib: u64,
    /// What a cold build costs, for the refusal message: `about 30 GB`.
    pub cold_build_cost: &'static str,
}

/// Whether `path` matches an entry of a path list: an entry ending in `/` is a directory
/// prefix, any other names one file exactly.
#[must_use]
pub fn path_listed(entries: &[&str], path: &str) -> bool {
    entries.iter().any(|entry| {
        if entry.ends_with('/') {
            path.starts_with(entry)
        } else {
            path == *entry
        }
    })
}
