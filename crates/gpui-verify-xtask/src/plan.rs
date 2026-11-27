//! The gate steps a run executes before its scenarios, decided from the gate level and the
//! [`Scope`] of the change. Pure: [`crate::checks`] runs them.

use crate::config::Check;
use crate::scope::{PackageTests, Scope};

/// How much the gates check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateLevel {
    /// The default: lint and test what the change reaches (see [`crate::scope`]).
    Changed,
    /// `--full`: the whole workspace, for CI and before merging.
    Full,
}

/// What runs the tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestRunner {
    /// `cargo nextest run`: one process per test, parallel across binaries, filtersets.
    Nextest,
    /// `cargo test` with name filters, when nextest is not installed.
    Cargo,
}

/// What a step checks, which decides how it runs and what to do when it fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    Format,
    Clippy,
    /// An app-specific [`Check`]; the hint is its own.
    Check {
        hint: &'static str,
    },
    /// Runs with a throwaway `HOME`; nextest's per-test times are collected.
    Test(TestRunner),
}

/// One gate step: `cargo <args>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub name: String,
    pub kind: StepKind,
    pub args: Vec<String>,
}

impl Step {
    fn new(name: &str, kind: StepKind, args: &[&str]) -> Self {
        Self {
            name: name.to_owned(),
            kind,
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        }
    }

    /// What to do when it fails.
    #[must_use]
    pub const fn hint(&self) -> &'static str {
        match self.kind {
            StepKind::Format => "run `cargo fmt --all`",
            StepKind::Clippy => "fix the clippy findings above",
            StepKind::Check { hint } => hint,
            StepKind::Test(_) => "fix the failing tests above",
        }
    }

    /// The command line, for logs: `cargo clippy --workspace …`.
    #[must_use]
    pub fn command(&self) -> String {
        format!("cargo {}", self.args.join(" "))
    }
}

const DENY_WARNINGS: [&str; 3] = ["--", "-D", "warnings"];

/// The gate steps for `scope`, in order, failing fast: formatting, the app's `checks`, clippy over every target
/// of the changed packages, clippy over the whole workspace's plain build (no test cfg, so it
/// catches test-support-only code leaking into the build without code generation), then the
/// selected tests. [`GateLevel::Full`] checks the whole workspace whatever the scope.
#[must_use]
pub fn plan(level: GateLevel, scope: &Scope, runner: TestRunner, checks: &[Check]) -> Vec<Step> {
    let full = Scope::Workspace {
        reason: "--full".to_owned(),
    };
    let scope = match level {
        GateLevel::Full => &full,
        GateLevel::Changed => scope,
    };
    let mut steps = vec![Step::new(
        "fmt",
        StepKind::Format,
        &["fmt", "--all", "--check"],
    )];
    steps.extend(
        checks
            .iter()
            .map(|check| Step::new(check.name, StepKind::Check { hint: check.hint }, check.args)),
    );
    match scope {
        Scope::Workspace { .. } => {
            steps.push(clippy(
                "clippy (workspace, all targets)",
                &["--workspace", "--all-targets"],
            ));
            steps.push(clippy("clippy (workspace, plain build)", &["--workspace"]));
            steps.push(match runner {
                TestRunner::Nextest => Step::new(
                    "test",
                    StepKind::Test(runner),
                    &[
                        "nextest",
                        "run",
                        "--workspace",
                        "--locked",
                        "--no-tests=warn",
                    ],
                ),
                TestRunner::Cargo => Step::new(
                    "test",
                    StepKind::Test(runner),
                    &["test", "--workspace", "--locked"],
                ),
            });
        }
        Scope::Packages(packages) => {
            if !packages.changed.is_empty() {
                let mut args: Vec<&str> = packages
                    .changed
                    .iter()
                    .flat_map(|name| ["-p", name.as_str()])
                    .collect();
                args.push("--all-targets");
                steps.push(clippy("clippy (changed packages, all targets)", &args));
            }
            steps.push(clippy("clippy (workspace, plain build)", &["--workspace"]));
            steps.extend(test_steps(&packages.tests, runner));
        }
    }
    steps
}

fn clippy(name: &str, scope: &[&str]) -> Step {
    let mut args = vec!["clippy"];
    args.extend(scope);
    args.push("--locked");
    args.extend(DENY_WARNINGS);
    Step::new(name, StepKind::Clippy, &args)
}

/// The selected tests: one nextest run with a filterset, or `cargo test` runs (one for the
/// packages tested in full, one per module-filtered package, since name filters apply to every
/// package in an invocation).
fn test_steps(
    tests: &std::collections::BTreeMap<String, PackageTests>,
    runner: TestRunner,
) -> Vec<Step> {
    if tests.is_empty() {
        return Vec::new();
    }
    let packages: Vec<&str> = tests
        .keys()
        .flat_map(|name| ["-p", name.as_str()])
        .collect();
    match runner {
        TestRunner::Nextest => {
            let mut args = vec!["nextest", "run", "--locked", "--no-tests=warn"];
            args.extend(&packages);
            let filter = filterset(tests);
            if let Some(filter) = &filter {
                args.extend(["-E", filter.as_str()]);
            }
            vec![Step::new("test", StepKind::Test(runner), &args)]
        }
        TestRunner::Cargo => {
            let mut steps = Vec::new();
            let full: Vec<&str> = tests
                .iter()
                .filter(|(_, selected)| **selected == PackageTests::All)
                .flat_map(|(name, _)| ["-p", name.as_str()])
                .collect();
            if !full.is_empty() {
                let mut args = vec!["test", "--locked"];
                args.extend(full);
                steps.push(Step::new("test", StepKind::Test(runner), &args));
            }
            for (name, selected) in tests {
                if let PackageTests::Modules(modules) = selected {
                    let mut args = vec!["test", "--locked", "-p", name.as_str(), "--"];
                    let filters: Vec<String> =
                        modules.iter().map(|module| format!("{module}::")).collect();
                    args.extend(filters.iter().map(String::as_str));
                    steps.push(Step::new(
                        &format!("test ({name}, filtered)"),
                        StepKind::Test(runner),
                        &args,
                    ));
                }
            }
            steps
        }
    }
}

/// A nextest filterset narrowing module-scoped packages to their modules, or `None` when every
/// selected package runs in full.
fn filterset(tests: &std::collections::BTreeMap<String, PackageTests>) -> Option<String> {
    if tests
        .values()
        .all(|selected| *selected == PackageTests::All)
    {
        return None;
    }
    let terms: Vec<String> = tests
        .iter()
        .map(|(name, selected)| match selected {
            PackageTests::All => format!("package({name})"),
            PackageTests::Modules(modules) => {
                let modules: Vec<String> = modules
                    .iter()
                    .map(|module| format!("test(/^{module}::/)"))
                    .collect();
                format!("(package({name}) & ({}))", modules.join(" | "))
            }
        })
        .collect();
    Some(terms.join(" | "))
}

#[cfg(test)]
mod tests {
    use super::{GateLevel, StepKind, TestRunner, plan};
    use crate::scope::{PackageScope, PackageTests, Scope};
    use std::collections::{BTreeMap, BTreeSet};

    fn commands(level: GateLevel, scope: &Scope, runner: TestRunner) -> Vec<String> {
        plan(level, scope, runner, &[])
            .iter()
            .map(super::Step::command)
            .collect()
    }

    fn usage_change() -> Scope {
        Scope::Packages(PackageScope {
            changed: BTreeSet::from(["kitling".to_owned()]),
            tests: BTreeMap::from([(
                "kitling".to_owned(),
                PackageTests::Modules(BTreeSet::from([
                    "presentation::routes::usage::usage_view".to_owned(),
                    "presentation::verify".to_owned(),
                ])),
            )]),
            reasons: Vec::new(),
        })
    }

    #[test]
    fn full_checks_the_whole_workspace_whatever_changed() {
        for scope in [usage_change(), Scope::Packages(PackageScope::default())] {
            assert_eq!(
                commands(GateLevel::Full, &scope, TestRunner::Nextest),
                [
                    "cargo fmt --all --check",
                    "cargo clippy --workspace --all-targets --locked -- -D warnings",
                    "cargo clippy --workspace --locked -- -D warnings",
                    "cargo nextest run --workspace --locked --no-tests=warn",
                ]
            );
        }
        assert_eq!(
            commands(GateLevel::Full, &usage_change(), TestRunner::Cargo)
                .last()
                .map(String::as_str),
            Some("cargo test --workspace --locked")
        );
    }

    #[test]
    fn app_checks_run_after_formatting_at_every_level() {
        const CHECKS: &[crate::config::Check] = &[crate::config::Check {
            name: "arch",
            args: &["xtask", "arch"],
            hint: "fix the layering",
        }];
        for level in [GateLevel::Changed, GateLevel::Full] {
            let steps = plan(level, &usage_change(), TestRunner::Nextest, CHECKS);
            assert_eq!(steps[1].command(), "cargo xtask arch");
            assert_eq!(steps[1].hint(), "fix the layering");
        }
    }

    #[test]
    fn a_route_change_lints_its_package_and_filters_its_tests() {
        assert_eq!(
            commands(GateLevel::Changed, &usage_change(), TestRunner::Nextest),
            [
                "cargo fmt --all --check",
                "cargo clippy -p kitling --all-targets --locked -- -D warnings",
                "cargo clippy --workspace --locked -- -D warnings",
                "cargo nextest run --locked --no-tests=warn -p kitling -E (package(kitling) & \
                 (test(/^presentation::routes::usage::usage_view::/) | \
                 test(/^presentation::verify::/)))",
            ]
        );
        assert_eq!(
            commands(GateLevel::Changed, &usage_change(), TestRunner::Cargo)
                .last()
                .map(String::as_str),
            Some(
                "cargo test --locked -p kitling -- presentation::routes::usage::usage_view:: \
                 presentation::verify::"
            )
        );
    }

    #[test]
    fn mixed_scopes_filter_only_the_scoped_package() {
        let scope = Scope::Packages(PackageScope {
            changed: BTreeSet::from(["kitling".to_owned(), "xtask".to_owned()]),
            tests: BTreeMap::from([
                (
                    "kitling".to_owned(),
                    PackageTests::Modules(BTreeSet::from(["a".to_owned()])),
                ),
                ("xtask".to_owned(), PackageTests::All),
            ]),
            reasons: Vec::new(),
        });
        let steps = plan(GateLevel::Changed, &scope, TestRunner::Nextest, &[]);
        assert_eq!(
            steps.last().map(super::Step::command).as_deref(),
            Some(
                "cargo nextest run --locked --no-tests=warn -p kitling -p xtask -E \
                 (package(kitling) & (test(/^a::/))) | package(xtask)"
            )
        );
        let cargo: Vec<String> = plan(GateLevel::Changed, &scope, TestRunner::Cargo, &[])
            .iter()
            .filter(|step| matches!(step.kind, StepKind::Test(_)))
            .map(super::Step::command)
            .collect();
        assert_eq!(
            cargo,
            [
                "cargo test --locked -p xtask",
                "cargo test --locked -p kitling -- a::",
            ]
        );
    }

    #[test]
    fn no_package_change_still_formats_and_lints_the_plain_build() {
        assert_eq!(
            commands(
                GateLevel::Changed,
                &Scope::Packages(PackageScope::default()),
                TestRunner::Nextest
            ),
            [
                "cargo fmt --all --check",
                "cargo clippy --workspace --locked -- -D warnings",
            ]
        );
    }

    #[test]
    fn a_workspace_wide_change_runs_like_full() {
        let scope = Scope::Workspace {
            reason: "Cargo.lock changed".to_owned(),
        };
        assert_eq!(
            commands(GateLevel::Changed, &scope, TestRunner::Nextest),
            commands(GateLevel::Full, &scope, TestRunner::Nextest)
        );
    }
}
