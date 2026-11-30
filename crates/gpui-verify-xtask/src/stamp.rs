//! `target/verify/last-pass`: proof that the current desktop and crate changes passed
//! verification, checked by the Stop hook (`scripts/verify-gate.sh` runs
//! `cargo xtask verify-stamp --gate`, see `gate.rs`) and by `cargo xtask verify-stamp --check`.

use std::{
    fs,
    path::Path,
    process::{Command as ProcessCommand, Stdio},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::support::{sha256_hex, write_json_replacing};

/// The stamp file relative to the target directory.
pub const STAMP_FILE: &str = "verify/last-pass";

/// The tree state a passing verification covered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub head: String,
    pub diff_sha256: String,
}

/// Records the tree state of `root` now.
///
/// The digest covers every path under `verified` that `git diff HEAD` lists (its modes, `HEAD`
/// blob, and status) with the hash of its working-tree contents, plus every untracked,
/// non-ignored file there with the hash of its contents, so a new file counts as a change.
///
/// Files are hashed directly instead of diffed: `git diff --binary` base85-encodes both sides
/// of every changed screenshot baseline (170 MB and 9 s for 442 baselines), and the gate hooks
/// stamp the tree around every shell command.
///
/// # Errors
///
/// Returns an error when git fails.
pub fn current(root: &Path, verified: &[&str]) -> Result<Stamp> {
    current_excluding(root, verified, &[])
}

/// Like [`current`], but ignores changes under each repository-relative directory in
/// `excluded`, so two stamps compare everything except those directories.
///
/// # Errors
///
/// Returns an error when git fails.
pub fn current_excluding(root: &Path, verified: &[&str], excluded: &[&str]) -> Result<Stamp> {
    tree(root, verified, excluded, Contents::Hashed)
}

/// A cheap fingerprint of the same files [`current`] covers, from their size and modification
/// time instead of their contents: two fingerprints differ when a file there was written in
/// between. For telling whether one shell command changed the tree, never as proof of a pass.
///
/// # Errors
///
/// Returns an error when git fails.
pub fn fingerprint(root: &Path, verified: &[&str]) -> Result<Stamp> {
    tree(root, verified, &[], Contents::Metadata)
}

/// How a changed file enters the digest.
#[derive(Clone, Copy)]
enum Contents {
    Hashed,
    Metadata,
}

fn tree(root: &Path, verified: &[&str], excluded: &[&str], contents: Contents) -> Result<Stamp> {
    let head = git(root, &["rev-parse", "HEAD"])?;
    let head = String::from_utf8_lossy(&head).trim().to_owned();
    let mut pathspecs: Vec<String> = verified.iter().map(|path| (*path).to_owned()).collect();
    pathspecs.extend(excluded.iter().map(|path| format!(":(exclude){path}")));
    let pathspecs: Vec<&str> = pathspecs.iter().map(String::as_str).collect();

    // `--raw -z` entries are `:<old mode> <new mode> <old blob> <new blob> <status>` then the
    // path; git compares sizes and contents itself, so a file only touched is not listed.
    let mut raw_args = vec![
        "diff",
        "HEAD",
        "--raw",
        "--no-renames",
        "--no-abbrev",
        "-z",
        "--",
    ];
    raw_args.extend(&pathspecs);
    let raw = git(root, &raw_args)?;
    let mut untracked_args = vec!["ls-files", "--others", "--exclude-standard", "-z", "--"];
    untracked_args.extend(&pathspecs);
    let untracked = git(root, &untracked_args)?;
    let mut untracked: Vec<&[u8]> = untracked
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .collect();
    untracked.sort_unstable();

    let mut hasher = Sha256::new();
    let mut hash_file = |kind: &[u8], path: &[u8], missing: &str| {
        let path_buf = root.join(String::from_utf8_lossy(path).as_ref());
        let digest = match contents {
            Contents::Hashed => fs::read(&path_buf).map(sha256_hex),
            Contents::Metadata => fs::metadata(&path_buf).map(|metadata| {
                let modified = metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |since| since.as_nanos());
                format!("{}:{modified}", metadata.len())
            }),
        }
        .unwrap_or_else(|_| missing.to_owned());
        hasher.update(kind);
        hasher.update(path);
        hasher.update(b"\0");
        hasher.update(digest.as_bytes());
    };
    let mut fields = raw.split(|byte| *byte == 0);
    while let (Some(meta), Some(path)) = (fields.next(), fields.next()) {
        hash_file(meta, path, "deleted");
    }
    for path in untracked {
        hash_file(b"\0untracked\0", path, "unreadable");
    }
    Ok(Stamp {
        head,
        diff_sha256: format!("{:x}", hasher.finalize()),
    })
}

/// Which gate level a passing run used. Either covers the tree for the Stop gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StampScope {
    /// The default gate: lints and tests scoped to what the change reaches.
    Changed,
    /// `--full`: the whole workspace. Stamps written before scopes existed were full runs.
    Full,
}

/// The `last-pass` file: the tree a passing run covered, and how thoroughly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pass {
    #[serde(flatten)]
    pub tree: Stamp,
    #[serde(default = "full_scope")]
    pub scope: StampScope,
}

const fn full_scope() -> StampScope {
    StampScope::Full
}

/// Writes `stamp`, passed at `scope`, to `<target>/verify/last-pass`.
///
/// # Errors
///
/// Returns an error when the file cannot be written.
pub fn write(target: &Path, stamp: &Stamp, scope: StampScope) -> Result<()> {
    write_json_replacing(
        &target.join(STAMP_FILE),
        &Pass {
            tree: stamp.clone(),
            scope,
        },
    )
}

/// The recorded pass, when there is a readable one.
#[must_use]
pub fn recorded(target: &Path) -> Option<Pass> {
    fs::read(target.join(STAMP_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Pass>(&bytes).ok())
}

/// The scope of the recorded pass when it covers `current` (at any scope). A missing or
/// unreadable stamp never matches.
#[must_use]
pub fn matching_scope(target: &Path, current: &Stamp) -> Option<StampScope> {
    recorded(target)
        .filter(|pass| pass.tree == *current)
        .map(|pass| pass.scope)
}

/// Whether the recorded stamp, at any scope, matches `current`.
#[must_use]
pub fn matches(target: &Path, current: &Stamp) -> bool {
    matching_scope(target, current).is_some()
}

fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = ProcessCommand::new("git")
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .context("could not run git")?;
    anyhow::ensure!(
        output.status.success(),
        "git {} failed with {}",
        args.join(" "),
        output.status
    );
    Ok(output.stdout)
}

/// Test support: makes `root` a git repository with `files` (path, contents) committed.
#[cfg(test)]
pub fn init_test_repo(root: &Path, files: &[(&str, &str)]) -> Result<()> {
    for (path, contents) in files {
        let path = root.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, contents)?;
    }
    let identity = [
        "-c",
        "user.name=verify",
        "-c",
        "user.email=verify@example.invalid",
        "-c",
        "commit.gpgsign=false",
    ];
    for args in [
        &["init", "--quiet"][..],
        &["add", "."],
        &["commit", "--quiet", "-m", "init"],
    ] {
        git(root, &[&identity[..], args].concat())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        STAMP_FILE, Stamp, StampScope, current, current_excluding, init_test_repo, matches,
        matching_scope, write,
    };

    const VERIFIED: &[&str] = &["apps/desktop", "crates"];
    use std::fs;

    #[test]
    fn only_an_identical_stamp_matches() -> anyhow::Result<()> {
        let target = tempfile::tempdir()?;
        let stamp = Stamp {
            head: "abc".to_owned(),
            diff_sha256: "123".to_owned(),
        };
        assert!(!matches(target.path(), &stamp), "no stamp yet");
        write(target.path(), &stamp, StampScope::Changed)?;
        assert!(matches(target.path(), &stamp));
        let moved = Stamp {
            head: "def".to_owned(),
            ..stamp.clone()
        };
        assert!(!matches(target.path(), &moved));
        let edited = Stamp {
            diff_sha256: "456".to_owned(),
            ..stamp
        };
        assert!(!matches(target.path(), &edited));
        Ok(())
    }

    #[test]
    fn either_scope_covers_the_tree() -> anyhow::Result<()> {
        let target = tempfile::tempdir()?;
        let stamp = Stamp {
            head: "abc".to_owned(),
            diff_sha256: "123".to_owned(),
        };
        for scope in [StampScope::Changed, StampScope::Full] {
            write(target.path(), &stamp, scope)?;
            assert_eq!(matching_scope(target.path(), &stamp), Some(scope));
        }
        let other = Stamp {
            diff_sha256: "456".to_owned(),
            ..stamp.clone()
        };
        assert_eq!(matching_scope(target.path(), &other), None);

        // A stamp written before scopes existed came from a fully gated run.
        fs::write(
            target.path().join(STAMP_FILE),
            r#"{"head":"abc","diff_sha256":"123"}"#,
        )?;
        assert_eq!(
            matching_scope(target.path(), &stamp),
            Some(StampScope::Full)
        );
        Ok(())
    }

    #[test]
    fn the_current_tree_hashes_deterministically() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        init_test_repo(temp.path(), &[("app/view.rs", "fn a() {}")])?;
        let first = super::current(temp.path(), VERIFIED)?;
        assert_eq!(super::current(temp.path(), VERIFIED)?, first);
        assert_eq!(first.head.len(), 40);
        assert_eq!(first.diff_sha256.len(), 64);
        Ok(())
    }

    #[test]
    fn excluded_directories_do_not_change_the_stamp() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let baselines = "apps/desktop/tests/visual-baselines";
        init_test_repo(
            root,
            &[
                ("apps/desktop/view.rs", "fn a() {}"),
                ("apps/desktop/tests/visual-baselines/a.png", "old"),
            ],
        )?;

        let excluding = |root| current_excluding(root, VERIFIED, &[baselines]);
        let (before, before_all) = (excluding(root)?, current(root, VERIFIED)?);
        fs::write(root.join(baselines).join("a.png"), "new")?;
        fs::write(root.join(baselines).join("b.png"), "added")?;
        assert_eq!(excluding(root)?, before, "baseline edits are ignored");
        assert_ne!(
            current(root, VERIFIED)?,
            before_all,
            "but count in the full stamp"
        );

        fs::write(root.join("apps/desktop/view.rs"), "fn b() {}")?;
        assert_ne!(excluding(root)?, before, "a tracked edit counts");
        fs::write(root.join("apps/desktop/view.rs"), "fn a() {}")?;
        fs::write(root.join("apps/desktop/new.rs"), "")?;
        assert_ne!(excluding(root)?, before, "an untracked file counts");
        Ok(())
    }

    #[test]
    fn every_edit_to_a_tracked_binary_file_changes_the_stamp() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let shot = "apps/desktop/tests/visual-baselines/a.png";
        init_test_repo(root, &[(shot, "\0old")])?;

        fs::write(root.join(shot), "\0first")?;
        let first = current(root, VERIFIED)?;
        fs::write(root.join(shot), "\0second")?;
        let second = current(root, VERIFIED)?;
        // A diff without `--binary` only says "Binary files differ" both times.
        assert_ne!(first, second, "a second edit to the same binary counts");
        fs::write(root.join(shot), "\0first")?;
        assert_eq!(
            current(root, VERIFIED)?,
            first,
            "the same contents stamp the same"
        );
        fs::remove_file(root.join(shot))?;
        assert_ne!(current(root, VERIFIED)?, first, "deleting it counts");
        Ok(())
    }
}
