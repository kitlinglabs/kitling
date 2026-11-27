//! `target/verify/gates.json`: the gate steps that passed on the current tree, so a later run
//! on an identical tree (a rerun, or `--update-baselines` after a passing run) skips them. A
//! step is keyed by its full command line, so a different scope is a different step; any tree
//! change invalidates every entry.

use std::{collections::BTreeSet, fs, path::PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::plan::Step;
use crate::stamp::Stamp;
use crate::support::{sha256_hex, write_json_replacing};

/// The cache file relative to the target directory.
pub const CACHE_FILE: &str = "verify/gates.json";

/// Whether earlier passes count (`--no-cache` ignores them, but still records new ones).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheMode {
    Use,
    Ignore,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    tree: Option<Stamp>,
    passed: BTreeSet<String>,
}

/// The passed steps for one tree.
#[derive(Debug)]
pub struct GateCache {
    path: PathBuf,
    record: Record,
    mode: CacheMode,
}

impl GateCache {
    /// Loads the cache at `path` for `tree`; entries recorded for another tree are dropped. A
    /// missing or unreadable file is an empty cache.
    #[must_use]
    pub fn load(path: PathBuf, tree: Stamp, mode: CacheMode) -> Self {
        let recorded = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Record>(&bytes).ok())
            .filter(|record| record.tree.as_ref() == Some(&tree));
        let record = recorded.unwrap_or(Record {
            tree: Some(tree),
            passed: BTreeSet::new(),
        });
        Self { path, record, mode }
    }

    /// Whether `step` already passed on this tree.
    #[must_use]
    pub fn passed(&self, step: &Step) -> bool {
        self.mode == CacheMode::Use && self.record.passed.contains(&key(step))
    }

    /// The tree the entries describe.
    #[must_use]
    pub const fn tree(&self) -> Option<&Stamp> {
        self.record.tree.as_ref()
    }

    /// Records that `step` passed on this tree.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be written.
    pub fn record(&mut self, step: &Step) -> Result<()> {
        self.record.passed.insert(key(step));
        write_json_replacing(&self.path, &self.record)
    }
}

/// A step's key: a digest of its command line.
fn key(step: &Step) -> String {
    sha256_hex(step.args.join("\0"))
}

#[cfg(test)]
mod tests {
    use super::{CacheMode, GateCache};
    use crate::plan::{Step, StepKind};
    use crate::stamp::Stamp;

    fn tree(diff: &str) -> Stamp {
        Stamp {
            head: "abc".to_owned(),
            diff_sha256: diff.to_owned(),
        }
    }

    fn step(args: &[&str]) -> Step {
        Step {
            name: "clippy".to_owned(),
            kind: StepKind::Clippy,
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        }
    }

    #[test]
    fn a_pass_is_reused_only_for_the_same_step_and_tree() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("verify/gates.json");
        let clippy = step(&["clippy", "-p", "a"]);
        let wider = step(&["clippy", "-p", "a", "-p", "b"]);

        let mut cache = GateCache::load(path.clone(), tree("1"), CacheMode::Use);
        assert!(!cache.passed(&clippy), "nothing recorded yet");
        cache.record(&clippy)?;

        let cache = GateCache::load(path.clone(), tree("1"), CacheMode::Use);
        assert!(cache.passed(&clippy), "same tree, same step");
        assert!(
            !cache.passed(&wider),
            "a different scope is a different step"
        );
        assert!(
            !GateCache::load(path.clone(), tree("1"), CacheMode::Ignore).passed(&clippy),
            "--no-cache"
        );

        let mut edited = GateCache::load(path.clone(), tree("2"), CacheMode::Use);
        assert!(!edited.passed(&clippy), "a tree change invalidates");
        edited.record(&wider)?;
        let back = GateCache::load(path, tree("1"), CacheMode::Use);
        assert!(
            !back.passed(&clippy),
            "only the latest tree is kept, so returning to an old tree re-runs"
        );
        Ok(())
    }

    #[test]
    fn an_unreadable_cache_is_empty() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("gates.json");
        std::fs::write(&path, "not json")?;
        let cache = GateCache::load(path, tree("1"), CacheMode::Use);
        assert!(!cache.passed(&step(&["fmt"])));
        assert_eq!(cache.tree(), Some(&tree("1")));
        Ok(())
    }
}
