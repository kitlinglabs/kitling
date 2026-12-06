//! `cargo xtask refusals`: counts test asserts that accept any error, `assert!(x.is_err())`,
//! which `docs/testing.md` forbids because they also pass when a call fails for the wrong
//! reason.
//!
//! The count is a ratchet over [`KNOWN`]: more fails, and fewer fails until [`KNOWN`] is lowered
//! to match, so every fix is kept. Match the error instead:
//! `assert!(matches!(result, Err(Error::Refused { .. })), "{result:?}")`.

use std::{fs, path::Path};

use anyhow::{Context, Result};
use regex::Regex;

use super::{EXIT_REGRESSION, arch::collect_rust_files, failure};
use crate::support::fs::repo_root;

/// Bare refusal asserts left in the workspace. Lower it as they are fixed; never raise it.
const KNOWN: usize = 107;

/// Where the workspace's Rust code lives; `patches/` is vendored upstream code.
const ROOTS: [&str; 3] = ["crates", "apps", "xtask"];

/// This gate's own source, left out of the count.
const SELF: &str = "xtask/src/commands/refusals.rs";

pub fn run() -> Result<()> {
    let root = repo_root()?;
    let found = count(&root)?;
    let message = match found.cmp(&KNOWN) {
        std::cmp::Ordering::Equal => {
            println!("refusals: {found} bare `is_err()` asserts left");
            return Ok(());
        }
        std::cmp::Ordering::Greater => format!(
            "refusals: {found} bare `assert!(x.is_err())`, more than the {KNOWN} known; match \
             the error variant instead (docs/testing.md)"
        ),
        std::cmp::Ordering::Less => format!(
            "refusals: {found} bare `assert!(x.is_err())` left; lower `KNOWN` in \
             xtask/src/commands/refusals.rs from {KNOWN} to {found}"
        ),
    };
    Err(failure(EXIT_REGRESSION, message))
}

fn count(root: &Path) -> Result<usize> {
    let pattern = bare_refusal()?;
    let mut files = Vec::new();
    for dir in ROOTS {
        collect_rust_files(&root.join(dir), &mut files)?;
    }
    // This file names the pattern in its docs, messages and self-test.
    let own = root.join(SELF);
    let mut found = 0;
    for file in files.into_iter().filter(|file| *file != own) {
        let source = fs::read_to_string(&file)
            .with_context(|| format!("could not read {}", file.display()))?;
        found += pattern.find_iter(&source).count();
    }
    Ok(found)
}

/// `assert!(` up to `.is_err()` as its last call, within one statement.
fn bare_refusal() -> Result<Regex> {
    Regex::new(r"assert!\(\s*[^;]*?\.is_err\(\)\s*[,)]").context("invalid refusal pattern")
}

#[cfg(test)]
mod tests {
    use super::bare_refusal;

    #[test]
    fn only_asserts_that_accept_any_error_count() -> anyhow::Result<()> {
        let pattern = bare_refusal()?;
        for (source, bare) in [
            ("assert!(result.is_err());", true),
            ("assert!(read(&host).is_err(), \"retired\");", true),
            (
                "assert!(\n    store\n        .open(path)\n        .is_err()\n);",
                true,
            ),
            (
                "assert!(matches!(result, Err(Error::Refused { .. })));",
                false,
            ),
            ("assert!(result.is_ok());", false),
            (
                "let failed = result.is_err();\nassert!(failed_before);",
                false,
            ),
        ] {
            assert_eq!(pattern.is_match(source), bare, "{source}");
        }
        Ok(())
    }
}
