//! `cargo xtask mutants <package>`: mutation testing for one package, on demand (never a gate).
//!
//! Wraps [`cargo mutants`](https://mutants.rs) under nextest. A surviving ("missed") mutant in
//! non-trivial code is a missing test; a test that never uniquely catches one is a deletion
//! candidate (`docs/testing.md`). By default only the code changed against `--base` is mutated.
//!
//! It mutates in place: a copy of the tree would live at a new path, and every new path is a
//! cold ~30 GB build (`.cargo/config.toml` keys the build directory by workspace path). So run it
//! while no other session edits this tree; cargo-mutants restores each file after its mutant.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use clap::Args;

use super::{EXIT_REGRESSION, EXIT_TOOL_UNAVAILABLE, failure};

#[derive(Debug, Args)]
pub struct Options {
    /// The workspace package to mutate (`domain`, `engine`, …).
    package: String,
    /// Mutate only the code changed against this git ref.
    #[arg(long, default_value = "HEAD", conflicts_with = "all")]
    base: String,
    /// Mutate the whole package instead of only the changed code.
    #[arg(long)]
    all: bool,
    /// More arguments for `cargo mutants`, after `--`.
    #[arg(last = true)]
    extra: Vec<String>,
}

/// Runs `cargo mutants` on one package.
///
/// # Errors
///
/// Fails when cargo-mutants is missing (exit 5), when the diff cannot be written, or when any
/// mutant was missed or timed out (exit 4).
pub fn run(options: &Options) -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .context("xtask has no parent directory")?;
    let installed = gpui_verify_xtask::cargo_command()
        .args(["mutants", "--version"])
        .output()
        .is_ok_and(|output| output.status.success());
    if !installed {
        return Err(failure(
            EXIT_TOOL_UNAVAILABLE,
            "cargo-mutants is not installed: `cargo install --locked cargo-mutants`",
        ));
    }
    let diff = if options.all {
        None
    } else {
        Some(write_diff(root, &options.base)?)
    };
    let status = gpui_verify_xtask::cargo_command()
        .args(arguments(options, diff.as_deref()))
        .current_dir(root)
        .status()
        .context("could not run cargo mutants")?;
    if status.success() {
        return Ok(());
    }
    Err(failure(
        EXIT_REGRESSION,
        format!(
            "cargo mutants exited with {status}: some mutants were missed or timed out (see \
             mutants.out/outcomes.json)"
        ),
    ))
}

/// The diff against `base` that `--in-diff` reads, under the target directory.
fn write_diff(root: &Path, base: &str) -> Result<PathBuf> {
    let output = Command::new("git")
        .args(["diff", base, "--"])
        .current_dir(root)
        .output()
        .context("could not run git diff")?;
    anyhow::ensure!(output.status.success(), "git diff {base} failed");
    let path = root.join("target/mutants.diff");
    fs::create_dir_all(root.join("target"))?;
    fs::write(&path, output.stdout)
        .with_context(|| format!("could not write {}", path.display()))?;
    Ok(path)
}

/// `cargo` arguments for one run: in place, under nextest, scoped to the package and the diff.
fn arguments(options: &Options, diff: Option<&Path>) -> Vec<OsString> {
    let mut arguments: Vec<OsString> =
        ["mutants", "--in-place", "--test-tool=nextest", "--package"]
            .into_iter()
            .map(OsString::from)
            .collect();
    arguments.push(options.package.clone().into());
    if let Some(diff) = diff {
        arguments.push("--in-diff".into());
        arguments.push(diff.into());
    }
    arguments.extend(options.extra.iter().map(OsString::from));
    arguments
}

#[cfg(test)]
mod tests {
    use super::{Options, arguments};
    use std::ffi::OsString;
    use std::path::Path;

    fn options(extra: &[&str]) -> Options {
        Options {
            package: "domain".to_owned(),
            base: "HEAD".to_owned(),
            all: false,
            extra: extra.iter().map(|value| (*value).to_owned()).collect(),
        }
    }

    #[test]
    fn a_run_is_in_place_under_nextest_and_scoped_to_the_package_and_diff() {
        let expected: Vec<OsString> = [
            "mutants",
            "--in-place",
            "--test-tool=nextest",
            "--package",
            "domain",
            "--in-diff",
            "target/mutants.diff",
            "--list",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        assert_eq!(
            arguments(
                &options(&["--list"]),
                Some(Path::new("target/mutants.diff"))
            ),
            expected
        );
        assert!(
            !arguments(&options(&[]), None).contains(&OsString::from("--in-diff")),
            "--all mutates the whole package"
        );
    }
}
