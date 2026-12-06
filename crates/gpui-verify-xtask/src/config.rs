//! What the orchestrator needs to know about one app: how to build its runner, where its
//! baselines live, which paths it verifies, and how changed paths map to scenarios.

use std::{path::Path, time::Duration};

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub package: &'static str,
    pub features: &'static [&'static str],
    pub binary: &'static str,
    /// The schema the runner's lines carry, as `gpui_verify::app::RunnerIdentity::schema`.
    pub schema: &'static str,
    pub sandbox_env: &'static str,
    pub sandbox_marker: &'static str,
    pub baseline_dir: &'static str,
    pub verified_paths: &'static [&'static str],
    pub selection: SelectionRules,
    pub tests: TestRules,
    pub checks: &'static [Check],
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
    pub prepare_data: fn(root: &Path, data_dir: &Path) -> anyhow::Result<()>,
    pub command: &'static str,
}

#[derive(Clone, Copy, Debug)]
pub struct Check {
    pub name: &'static str,
    pub args: &'static [&'static str],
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
    pub app_dir: &'static str,
    pub shared_dirs: &'static [&'static str],
    pub routes_dir: &'static str,
    pub route_prefixes: &'static [(&'static str, &'static str)],
}

#[derive(Clone, Copy, Debug)]
pub struct TestRules {
    /// Repository paths outside every package whose change affects every package, such as
    /// `Cargo.toml`, `Cargo.lock`, `.cargo/`, or vendored `[patch]` sources. A path ending in
    /// `/` is a directory prefix; any other entry names one file.
    pub workspace_wide: &'static [&'static str],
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
    pub package: &'static str,
    pub source_dir: &'static str,
    /// Shared infrastructure, relative to the repository root: a change here runs the
    /// package's whole suite. An entry ending in `/` is a directory prefix; any other entry
    /// names one file.
    pub shared: &'static [&'static str],
    pub always: &'static [&'static str],
}

#[derive(Clone, Copy, Debug)]
pub struct DiskGuard {
    pub cold_build_min_free_gib: u64,
    pub warm_build_min_free_gib: u64,
    pub cold_build_cost: &'static str,
}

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
