//! A coding agent's Stop hook decision.
//!
//! Stopping is blocked while changes to the verified paths are not covered by
//! `target/verify/last-pass`, up to [`MAX_BLOCKS`] consecutive times on an identical tree.
//! After that the agent may stop, with a loud note that the tree is unverified, so an agent that
//! genuinely cannot verify (no GPU, for example) is not trapped in a loop.
//!
//! Several sessions may share one working tree, so the `verify-gate` hooks ([`hook`]) block only
//! a session that changed a verified path itself: an edit tool naming one, or a shell command
//! during which the verified paths changed. A session that changed nothing may always stop.
//! `cargo xtask verify-stamp --gate` ([`run`]) has no session and decides on the tree alone.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command as ProcessCommand, Stdio},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::stamp::{self, Stamp};
use crate::support::{remove_file, write_json_replacing};

/// The block counter relative to the target directory.
pub const BLOCKS_FILE: &str = "verify/gate-blocks";

/// Per-session records (`<session>/dirty`, `<session>/blocks`, `<session>/bash-<call>`)
/// relative to the target directory.
pub const SESSIONS_DIR: &str = "verify/sessions";

/// Marks a session that changed a verified path.
const DIRTY_FILE: &str = "dirty";

/// A session's block counter, inside its directory.
const SESSION_BLOCKS_FILE: &str = "blocks";

/// The hook events the gate records or decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    /// After an edit tool (`Edit`, `Write`, `MultiEdit`, `NotebookEdit`) ran.
    Edited,
    /// Before a shell command runs.
    BeforeBash,
    /// After a shell command ran.
    AfterBash,
    /// The agent wants to stop.
    Stop,
}

/// The fields of a hook's JSON input the gate reads; everything else is ignored.
#[derive(Debug, Default, Deserialize)]
pub struct HookInput {
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub tool_use_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub tool_input: ToolInput,
}

/// The edited file named by an edit tool's input.
#[derive(Debug, Default, Deserialize)]
pub struct ToolInput {
    #[serde(default)]
    pub file_path: Option<PathBuf>,
    #[serde(default)]
    pub notebook_path: Option<PathBuf>,
}

/// Handles one hook event for the session `input` names.
///
/// Recording events always allow; [`HookEvent::Stop`] decides. Without a session id the changes
/// cannot be attributed, so a stop is decided on the tree alone, as [`run`] does.
///
/// # Errors
///
/// Returns an error when git fails or a session record cannot be read or written.
pub fn hook(
    root: &Path,
    target: &Path,
    verified: &[&str],
    event: HookEvent,
    input: &HookInput,
) -> Result<Decision> {
    let Some(session) = input.session_id.as_deref().and_then(file_name_part) else {
        return match event {
            HookEvent::Stop => run(root, target, verified),
            HookEvent::Edited | HookEvent::BeforeBash | HookEvent::AfterBash => Ok(Decision::Allow),
        };
    };
    let session = target.join(SESSIONS_DIR).join(session);
    match event {
        HookEvent::Edited => {
            if edits_verified_path(root, verified, input) {
                mark_dirty(&session)?;
            }
        }
        HookEvent::BeforeBash => {
            // Read back by the matching AfterBash only; it needs no durability, and this runs
            // before every shell command, so no fsync and only a metadata fingerprint.
            let path = session.join(bash_file(input));
            fs::create_dir_all(&session)
                .with_context(|| format!("could not create {}", session.display()))?;
            fs::write(
                &path,
                serde_json::to_vec(&stamp::fingerprint(root, verified)?)?,
            )
            .with_context(|| format!("could not write {}", path.display()))?;
        }
        HookEvent::AfterBash => {
            let path = session.join(bash_file(input));
            // A missing record (the hook was installed mid-command) cannot tell; never guess dirty.
            let before = fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Stamp>(&bytes).ok());
            remove_file(&path)?;
            if let Some(before) = before
                && before != stamp::fingerprint(root, verified)?
            {
                mark_dirty(&session)?;
            }
        }
        HookEvent::Stop => return stop(root, target, verified, &session),
    }
    Ok(Decision::Allow)
}

/// A dirty session is decided on the tree with its own counter; a pass or a clean tree ends
/// the session's record. A session that changed nothing may stop.
fn stop(root: &Path, target: &Path, verified: &[&str], session: &Path) -> Result<Decision> {
    if !session.join(DIRTY_FILE).exists() {
        return Ok(Decision::Allow);
    }
    let decision = decide_tree(root, target, verified, &session.join(SESSION_BLOCKS_FILE))?;
    if decision == Decision::Allow {
        match fs::remove_dir_all(session) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error)
                    .with_context(|| format!("could not remove {}", session.display()));
            }
            _ => {}
        }
    }
    Ok(decision)
}

fn mark_dirty(session: &Path) -> Result<()> {
    fs::create_dir_all(session)
        .with_context(|| format!("could not create {}", session.display()))?;
    let path = session.join(DIRTY_FILE);
    fs::write(&path, b"").with_context(|| format!("could not write {}", path.display()))
}

fn bash_file(input: &HookInput) -> String {
    let call = input
        .tool_use_id
        .as_deref()
        .and_then(file_name_part)
        .unwrap_or("call");
    format!("bash-{call}")
}

/// `value` when it is safe as one path component: ASCII letters, digits, `-` and `_`.
fn file_name_part(value: &str) -> Option<&str> {
    (!value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
    .then_some(value)
}

/// Whether the edit tool's file lies under one of the verified repository paths.
fn edits_verified_path(root: &Path, verified: &[&str], input: &HookInput) -> bool {
    let Some(file) = input
        .tool_input
        .file_path
        .as_deref()
        .or(input.tool_input.notebook_path.as_deref())
    else {
        return false;
    };
    let file = if file.is_absolute() {
        file.to_path_buf()
    } else {
        input.cwd.as_deref().unwrap_or(root).join(file)
    };
    let file = fs::canonicalize(&file).unwrap_or(file);
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    file.strip_prefix(&root)
        .is_ok_and(|relative| verified.iter().any(|path| relative.starts_with(path)))
}

/// Consecutive blocks on one tree before stopping is allowed anyway.
pub const MAX_BLOCKS: u32 = 3;

/// How many consecutive stops were blocked on `tree`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocks {
    pub tree: Stamp,
    pub count: u32,
}

/// The verification state of the working tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tree {
    /// No change under the verified paths against `HEAD`.
    Clean,
    /// `last-pass` matches the tree.
    Verified,
    /// Changes that no passing run covers.
    Unverified(Stamp),
}

/// What the hook does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Block this stop; it is the `count`th consecutive block on this tree.
    Block {
        count: u32,
    },
    /// Allow stopping on an unverified tree after [`MAX_BLOCKS`] blocks.
    GiveUp,
}

/// How the counter file changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    Write(Blocks),
    Clear,
}

/// Decides a stop from the `previous` counter and the current `tree`.
///
/// The counter resets when the tree is clean or verified, and restarts at one when the tree
/// differs from the one it counted.
#[must_use]
pub fn decide(previous: Option<Blocks>, tree: Tree) -> (Decision, Record) {
    let Tree::Unverified(current) = tree else {
        return (Decision::Allow, Record::Clear);
    };
    let count = previous
        .filter(|blocks| blocks.tree == current)
        .map_or(0, |blocks| blocks.count);
    if count >= MAX_BLOCKS {
        return (
            Decision::GiveUp,
            Record::Write(Blocks {
                tree: current,
                count,
            }),
        );
    }
    let count = count + 1;
    (
        Decision::Block { count },
        Record::Write(Blocks {
            tree: current,
            count,
        }),
    )
}

/// Reads the tree state, decides, and updates the counter under `target`.
///
/// # Errors
///
/// Returns an error when git fails or the counter cannot be written.
pub fn run(root: &Path, target: &Path, verified: &[&str]) -> Result<Decision> {
    decide_tree(root, target, verified, &target.join(BLOCKS_FILE))
}

/// Reads the tree state, decides, and updates the counter at `counter`.
fn decide_tree(root: &Path, target: &Path, verified: &[&str], counter: &Path) -> Result<Decision> {
    let tree = if is_clean(root, verified)? {
        Tree::Clean
    } else {
        let current = stamp::current(root, verified)?;
        if stamp::matches(target, &current) {
            Tree::Verified
        } else {
            Tree::Unverified(current)
        }
    };
    // A missing or unreadable counter starts from zero.
    let previous = fs::read(counter)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Blocks>(&bytes).ok());
    let (decision, record) = decide(previous, tree);
    match record {
        Record::Write(blocks) => write_json_replacing(counter, &blocks)?,
        Record::Clear => remove_file(counter)?,
    }
    Ok(decision)
}

/// Whether the verified paths have no tracked or untracked (non-ignored) change against `HEAD`.
fn is_clean(root: &Path, verified: &[&str]) -> Result<bool> {
    let output = ProcessCommand::new("git")
        .args(["status", "--porcelain", "--"])
        .args(verified)
        .current_dir(root)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .context("could not run git")?;
    anyhow::ensure!(
        output.status.success(),
        "git status failed with {}",
        output.status
    );
    Ok(output.stdout.is_empty())
}

#[cfg(test)]
mod tests {
    use super::{
        BLOCKS_FILE, Blocks, Decision, HookEvent, HookInput, MAX_BLOCKS, Record, SESSIONS_DIR,
        ToolInput, Tree, decide, hook, run,
    };
    use crate::stamp::{self, Stamp};

    const VERIFIED: &[&str] = &["apps/desktop", "crates"];

    fn tree(diff: &str) -> Stamp {
        Stamp {
            head: "abc".to_owned(),
            diff_sha256: diff.to_owned(),
        }
    }

    /// Replays stops on `trees`, carrying the counter between them.
    fn replay(trees: impl IntoIterator<Item = Tree>) -> Vec<Decision> {
        let mut blocks = None;
        trees
            .into_iter()
            .map(|state| {
                let (decision, record) = decide(blocks.take(), state);
                if let Record::Write(written) = record {
                    blocks = Some(written);
                }
                decision
            })
            .collect()
    }

    #[test]
    fn blocks_an_unchanged_unverified_tree_three_times_then_allows() {
        let stops = replay(std::iter::repeat_n(Tree::Unverified(tree("1")), 5));
        assert_eq!(
            stops,
            [
                Decision::Block { count: 1 },
                Decision::Block { count: 2 },
                Decision::Block { count: MAX_BLOCKS },
                Decision::GiveUp,
                Decision::GiveUp,
            ]
        );
    }

    #[test]
    fn an_edit_or_a_pass_restarts_the_count() {
        let stops = replay([
            Tree::Unverified(tree("1")),
            Tree::Unverified(tree("1")),
            Tree::Unverified(tree("2")),
            Tree::Verified,
            Tree::Unverified(tree("2")),
            Tree::Clean,
            Tree::Unverified(tree("2")),
        ]);
        assert_eq!(
            stops,
            [
                Decision::Block { count: 1 },
                Decision::Block { count: 2 },
                Decision::Block { count: 1 },
                Decision::Allow,
                Decision::Block { count: 1 },
                Decision::Allow,
                Decision::Block { count: 1 },
            ]
        );
        let previous = Some(Blocks {
            tree: tree("1"),
            count: MAX_BLOCKS,
        });
        assert_eq!(
            decide(previous, Tree::Verified),
            (Decision::Allow, Record::Clear)
        );
    }

    fn session(id: &str) -> HookInput {
        HookInput {
            session_id: Some(id.to_owned()),
            tool_use_id: Some("toolu_1".to_owned()),
            ..HookInput::default()
        }
    }

    fn edit(id: &str, file: std::path::PathBuf) -> HookInput {
        HookInput {
            tool_input: ToolInput {
                file_path: Some(file),
                notebook_path: None,
            },
            ..session(id)
        }
    }

    /// A repository with a committed verified file, changed afterwards by "someone else".
    fn dirty_repo() -> anyhow::Result<(tempfile::TempDir, tempfile::TempDir)> {
        let repo = tempfile::tempdir()?;
        let target = tempfile::tempdir()?;
        stamp::init_test_repo(repo.path(), &[("apps/desktop/view.rs", "fn a() {}")])?;
        std::fs::write(repo.path().join("apps/desktop/view.rs"), "fn b() {}")?;
        Ok((repo, target))
    }

    #[test]
    fn a_session_that_changed_nothing_may_stop_on_another_sessions_changes() -> anyhow::Result<()> {
        let (repo, target) = dirty_repo()?;
        let (root, target) = (repo.path(), target.path());
        let outside = edit("reader", root.join("docs/plan.md"));
        assert_eq!(
            hook(root, target, VERIFIED, HookEvent::Edited, &outside)?,
            Decision::Allow
        );
        for _ in 0..5 {
            assert_eq!(
                hook(root, target, VERIFIED, HookEvent::Stop, &session("reader"))?,
                Decision::Allow
            );
        }
        Ok(())
    }

    #[test]
    fn an_edit_to_a_verified_path_blocks_that_session_until_a_pass() -> anyhow::Result<()> {
        let (repo, target) = dirty_repo()?;
        let (root, target) = (repo.path(), target.path());
        let edited = edit("writer", root.join("apps/desktop/view.rs"));
        hook(root, target, VERIFIED, HookEvent::Edited, &edited)?;
        assert_eq!(
            hook(root, target, VERIFIED, HookEvent::Stop, &session("writer"))?,
            Decision::Block { count: 1 }
        );
        assert_eq!(
            hook(root, target, VERIFIED, HookEvent::Stop, &session("other"))?,
            Decision::Allow,
            "only the session that edited is blocked"
        );

        stamp::write(
            target,
            &stamp::current(root, VERIFIED)?,
            stamp::StampScope::Changed,
        )?;
        assert_eq!(
            hook(root, target, VERIFIED, HookEvent::Stop, &session("writer"))?,
            Decision::Allow
        );
        assert!(
            !target.join(SESSIONS_DIR).join("writer").exists(),
            "a pass ends the session's record"
        );
        Ok(())
    }

    #[test]
    fn a_relative_edit_path_resolves_against_the_hook_cwd() -> anyhow::Result<()> {
        let (repo, target) = dirty_repo()?;
        let (root, target) = (repo.path(), target.path());
        let edited = HookInput {
            cwd: Some(root.join("apps")),
            ..edit("writer", "desktop/view.rs".into())
        };
        hook(root, target, VERIFIED, HookEvent::Edited, &edited)?;
        assert_eq!(
            hook(root, target, VERIFIED, HookEvent::Stop, &session("writer"))?,
            Decision::Block { count: 1 }
        );
        Ok(())
    }

    #[test]
    fn a_shell_command_marks_the_session_only_when_verified_paths_change() -> anyhow::Result<()> {
        let (repo, target) = dirty_repo()?;
        let (root, target) = (repo.path(), target.path());
        hook(
            root,
            target,
            VERIFIED,
            HookEvent::BeforeBash,
            &session("shell"),
        )?;
        std::fs::write(root.join("notes.txt"), "outside the verified paths")?;
        hook(
            root,
            target,
            VERIFIED,
            HookEvent::AfterBash,
            &session("shell"),
        )?;
        assert_eq!(
            hook(root, target, VERIFIED, HookEvent::Stop, &session("shell"))?,
            Decision::Allow
        );

        hook(
            root,
            target,
            VERIFIED,
            HookEvent::BeforeBash,
            &session("shell"),
        )?;
        std::fs::write(root.join("apps/desktop/view.rs"), "fn c() {}")?;
        hook(
            root,
            target,
            VERIFIED,
            HookEvent::AfterBash,
            &session("shell"),
        )?;
        assert_eq!(
            hook(root, target, VERIFIED, HookEvent::Stop, &session("shell"))?,
            Decision::Block { count: 1 }
        );
        Ok(())
    }

    #[test]
    fn without_a_usable_session_id_a_stop_is_decided_on_the_tree() -> anyhow::Result<()> {
        let (repo, target) = dirty_repo()?;
        let (root, target) = (repo.path(), target.path());
        for input in [HookInput::default(), session("../escape")] {
            assert_eq!(
                hook(root, target, VERIFIED, HookEvent::Edited, &input)?,
                Decision::Allow
            );
        }
        assert_eq!(
            hook(
                root,
                target,
                VERIFIED,
                HookEvent::Stop,
                &HookInput::default()
            )?,
            Decision::Block { count: 1 }
        );
        assert_eq!(
            hook(
                root,
                target,
                VERIFIED,
                HookEvent::Stop,
                &session("../escape")
            )?,
            Decision::Block { count: 2 }
        );
        Ok(())
    }

    #[test]
    fn the_counter_persists_under_the_target_directory() -> anyhow::Result<()> {
        let repo = tempfile::tempdir()?;
        let target = tempfile::tempdir()?;
        let (root, target) = (repo.path(), target.path());
        stamp::init_test_repo(root, &[("apps/desktop/view.rs", "fn a() {}")])?;
        assert_eq!(
            run(root, target, VERIFIED)?,
            Decision::Allow,
            "a clean tree"
        );

        std::fs::write(root.join("apps/desktop/view.rs"), "fn b() {}")?;
        assert_eq!(run(root, target, VERIFIED)?, Decision::Block { count: 1 });
        assert_eq!(run(root, target, VERIFIED)?, Decision::Block { count: 2 });

        stamp::write(
            target,
            &stamp::current(root, VERIFIED)?,
            stamp::StampScope::Changed,
        )?;
        assert_eq!(
            run(root, target, VERIFIED)?,
            Decision::Allow,
            "a verified tree"
        );
        assert!(
            !target.join(BLOCKS_FILE).exists(),
            "a pass clears the count"
        );
        assert_eq!(run(root, target, VERIFIED)?, Decision::Allow);
        Ok(())
    }
}
