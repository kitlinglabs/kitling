//! `cargo xtask verify` and `cargo xtask verify-stamp`: Kitling's settings for
//! `gpui_verify_xtask`, and the fixture Library each sandbox starts from. See
//! `docs/agent-verification.md`.

use std::{fs, path::Path};

use anyhow::{Context, Result};
use gpui_verify_xtask::{
    StampOptions, VerifyOptions,
    config::{Check, Config, DiskGuard, ModuleScope, SelectionRules, TestRules},
};

use super::fixtures;
use crate::support::fs::{copy_tree, repo_root};

pub const CONFIG: Config = Config {
    package: "kitling",
    features: &["verify"],
    binary: "kitling-desktop",
    schema: "kitling.verify/1",
    sandbox_env: "KITLING_VERIFY_SANDBOX",
    sandbox_marker: ".kitling-verify-sandbox",
    baseline_dir: "apps/desktop/tests/visual-baselines",
    verified_paths: &["apps/desktop", "crates"],
    selection: SelectionRules {
        app_dir: "apps/desktop/",
        shared_dirs: &["crates/"],
        routes_dir: "crates/desktop-features/src/routes/",
        // A route directory missing here (such as `search`, whose global search overlays every
        // route) selects every scenario.
        route_prefixes: &[
            ("contexts", "contexts"),
            ("discover", "discover"),
            ("library", "resources"),
            ("prompts", "prompts"),
            ("resource_editor", "resources"),
            ("resources", "resources"),
            ("settings", "settings"),
            ("setup", "setup"),
            ("usage", "usage"),
        ],
    },
    tests: TestRules {
        workspace_wide: &[
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            ".cargo/",
            "patches/",
        ],
        module_scoped: &[
            ModuleScope {
                package: "desktop-features",
                source_dir: "crates/desktop-features/src/",
                // Modules most routes build on: a change here runs the crate's whole suite. A
                // route's own files (`routes/<route>/…`) run only that module's tests; the
                // binary's scenario registry test runs too, since `kitling` depends on this crate.
                shared: &[
                    "crates/desktop-features/src/lib.rs",
                    "crates/desktop-features/src/actions.rs",
                    "crates/desktop-features/src/debounce.rs",
                    "crates/desktop-features/src/keymap.rs",
                    "crates/desktop-features/src/presenters.rs",
                    "crates/desktop-features/src/test_harness.rs",
                    "crates/desktop-features/src/features/",
                    "crates/desktop-features/src/shell/",
                    "crates/desktop-features/src/verify/",
                    "crates/desktop-features/src/routes/mod.rs",
                ],
                always: &[],
            },
            ModuleScope {
                package: "kitling",
                source_dir: "apps/desktop/src/",
                // The binary is the composition root: any change runs its whole suite.
                shared: &[
                    "apps/desktop/src/main.rs",
                    "apps/desktop/src/main_tests.rs",
                    "apps/desktop/src/infrastructure/",
                    "apps/desktop/src/verify_app.rs",
                    "apps/desktop/src/verify_app_tests.rs",
                ],
                always: &["verify_app"],
            },
        ],
    },
    checks: &[
        Check {
            name: "arch",
            args: &["xtask", "arch"],
            hint: "make the dependency point inward (docs/internals/01-architecture.md); after a fix, \
                   run `cargo xtask arch --prune`",
        },
        Check {
            name: "refusals",
            args: &["xtask", "refusals"],
            hint: "match the refusal's error variant instead of a bare `is_err()` assert \
                   (docs/testing.md); after fixing some, lower `KNOWN` as the message says",
        },
        Check {
            name: "skills",
            args: &["xtask", "skills"],
            hint: "after a gpui-component bump, run \
                   `.claude/skills/kitling-gpui/scripts/sync-upstream.sh`; otherwise update the \
                   skill text named above to the code as it is now",
        },
    ],
    // A cold build of this workspace (a new worktree) writes about 30 GB into its `target/`.
    disk: DiskGuard {
        cold_build_min_free_gib: 40,
        warm_build_min_free_gib: 10,
        cold_build_cost: "about 30 GB",
    },
    retained_runs: 10,
    retained_reports: 50,
    // Far above a real run; this only stops a runner stuck on its foreground thread.
    runner_timeout: std::time::Duration::from_mins(30),
    prepare_data: prepare_library,
    command: "cargo xtask verify",
};

/// `cargo xtask verify`'s arguments: the orchestrator's, and `--library-copy`'s.
#[derive(Debug, clap::Args)]
pub struct VerifyArgs {
    #[command(flatten)]
    pub options: VerifyOptions,
    #[command(flatten)]
    pub library_copy: super::verify_library_copy::Options,
}

pub fn run(args: &VerifyArgs) -> Result<()> {
    match &args.library_copy.library_copy {
        Some(library) => {
            super::verify_library_copy::run(&args.options, &args.library_copy, library)
        }
        None => gpui_verify_xtask::run(&CONFIG, &repo_root()?, &args.options),
    }
}

pub fn check_stamp(options: &StampOptions) -> Result<()> {
    gpui_verify_xtask::check_stamp(&CONFIG, &repo_root()?, options)
}

/// Copies the desktop fixture Library into `data_dir`, generating it first when it is missing.
/// A fixture generated before a schema change fails every fixture-backed scenario, so the
/// sandbox copy is validated (never the shared fixture) and a stale fixture is rebuilt.
fn prepare_library(root: &Path, data_dir: &Path) -> Result<()> {
    let fixture = root.join(fixtures::LIBRARY_FIXTURE);
    let source = root.join(fixtures::LIBRARY_FIXTURE_SOURCE);
    if !fixture.is_dir() {
        eprintln!("verify: generating {}", fixtures::LIBRARY_FIXTURE);
        fixtures::regenerate_library(&source, &fixture)?;
    }
    copy_tree(&fixture, data_dir)?;
    if let Err(error) = fixtures::validate_library(data_dir) {
        eprintln!(
            "verify: regenerating stale {} ({error:#})",
            fixtures::LIBRARY_FIXTURE
        );
        fixtures::regenerate_library(&source, &fixture)?;
        fs::remove_dir_all(data_dir)
            .with_context(|| format!("could not remove {}", data_dir.display()))?;
        copy_tree(&fixture, data_dir)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{fixtures, prepare_library};
    use crate::commands::{Cli, Command};
    use clap::Parser;
    use gpui_verify_xtask::StampMode;

    #[test]
    fn a_stale_fixture_is_regenerated_into_the_sandbox() -> anyhow::Result<()> {
        let real_root = crate::support::fs::repo_root()?;
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        crate::support::fs::copy_tree(
            &real_root.join(fixtures::LIBRARY_FIXTURE_SOURCE),
            &root.join(fixtures::LIBRARY_FIXTURE_SOURCE),
        )?;
        // A fixture left by an older schema: present, but not a library this build opens.
        let fixture = root.join(fixtures::LIBRARY_FIXTURE);
        std::fs::create_dir_all(&fixture)?;
        std::fs::write(fixture.join("workspace.db"), "written by an older schema")?;
        assert_eq!(
            fixtures::validate_library(&fixture)
                .err()
                .map(|error| error.to_string())
                .as_deref(),
            Some("library index enable library write-ahead log: file is not a database")
        );

        let data = root.join("sandbox/data");
        std::fs::create_dir_all(&data)?;
        prepare_library(root, &data)?;
        fixtures::validate_library(&data)?;
        fixtures::validate_library(&fixture)?;
        Ok(())
    }

    #[test]
    fn every_shared_test_path_exists() -> anyhow::Result<()> {
        let root = crate::support::fs::repo_root()?;
        for scoped in super::CONFIG.tests.module_scoped {
            assert!(
                root.join(scoped.source_dir).is_dir(),
                "{}",
                scoped.source_dir
            );
            for path in scoped.shared {
                assert!(
                    root.join(path).exists(),
                    "{path} is listed as shared but missing"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn parses_the_documented_flags() -> anyhow::Result<()> {
        let Command::Verify(args) = Cli::try_parse_from([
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
        let options = args.options;
        assert_eq!(options.changed.as_deref(), Some("HEAD"));
        assert_eq!(options.scenarios, ["resources/*", "settings/*"]);
        assert!(options.no_shots && options.skip_gates && options.json);
        assert_eq!(args.library_copy.library_copy, None);
        Ok(())
    }

    #[test]
    fn a_library_copy_runs_one_ad_hoc_scenario() -> anyhow::Result<()> {
        let Command::Verify(args) = Cli::try_parse_from([
            "xtask",
            "verify",
            "--library-copy",
            "/Library",
            "--adhoc",
            "a.json",
            "--runs",
            "3",
            "--release",
        ])?
        .command
        else {
            anyhow::bail!("expected verify");
        };
        assert_eq!(args.library_copy.runs, 3);
        assert!(args.library_copy.release);
        Ok(())
    }

    #[test]
    fn rejects_conflicting_flags() {
        use clap::error::ErrorKind::{ArgumentConflict, MissingRequiredArgument};
        for (arguments, kind) in [
            (
                &["xtask", "verify", "--update-baselines", "--no-shots"][..],
                ArgumentConflict,
            ),
            (
                &["xtask", "verify", "--adhoc", "a.json", "--scenario", "x"],
                ArgumentConflict,
            ),
            (&["xtask", "verify-stamp"], MissingRequiredArgument),
            // A copy runs an ad hoc scenario, never the registry, and never as a gate.
            (
                &["xtask", "verify", "--library-copy", "/Library"],
                MissingRequiredArgument,
            ),
            (
                &[
                    "xtask",
                    "verify",
                    "--library-copy",
                    "/L",
                    "--adhoc",
                    "a.json",
                    "--changed",
                ],
                ArgumentConflict,
            ),
            (
                &[
                    "xtask",
                    "verify",
                    "--library-copy",
                    "/L",
                    "--adhoc",
                    "a.json",
                    "--update-baselines",
                ],
                ArgumentConflict,
            ),
            (&["xtask", "verify", "--release"], MissingRequiredArgument),
        ] {
            assert_eq!(
                Cli::try_parse_from(arguments)
                    .map(drop)
                    .map_err(|error| error.kind()),
                Err(kind),
                "{arguments:?}"
            );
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
        Ok(())
    }
}
