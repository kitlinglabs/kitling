//! Crash-point sweep for the native replace transaction: stop after every write step, run
//! recovery (crashing it too, once, inside its own moves and deletes), and check that the old or
//! the new tree survives whole and nothing is left blocking.

use super::atomic_replace::{apply_rendered, crash};
use super::journal::{inspect_transaction, journal_paths};
use super::{
    JournalRecoveryPlan, inspect_artifact, recover_interrupted_apply, resolve_transaction,
};
use crate::fingerprint::target_fingerprint;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

type Tree = BTreeMap<String, Vec<u8>>;

const STEPS: [&str; 11] = [
    "staged",
    "journaled",
    "exchanged",
    "exchange-backed-up",
    "backed-up",
    "backup-journaled",
    "swapped",
    "committed",
    "discard-renamed",
    "removed-a-file",
    "backup-removed",
];

/// Points inside recovery itself, where a second crash may land before a second recovery.
const RECOVERY_CRASHES: [&str; 3] = ["discard-renamed", "removed-a-file", "put-back-aside"];

#[derive(Clone, Copy, Debug)]
enum Recovery {
    /// The apply path: `recover_interrupted_apply`, which knows no fingerprints.
    Apply,
    /// The ledger path: `inspect_transaction`, then `resolve_transaction` with its plan.
    Ledger,
}

#[derive(Clone, Copy, Debug)]
struct Case {
    directory: bool,
    had_current: bool,
    exchange: bool,
}

const CASES: [Case; 5] = [
    Case {
        directory: true,
        had_current: true,
        exchange: true,
    },
    Case {
        directory: true,
        had_current: true,
        exchange: false,
    },
    Case {
        directory: false,
        had_current: true,
        exchange: false,
    },
    Case {
        directory: true,
        had_current: false,
        exchange: false,
    },
    Case {
        directory: false,
        had_current: false,
        exchange: false,
    },
];

fn snapshot(path: &Path) -> Result<Option<Tree>, Box<dyn std::error::Error>> {
    fn walk(base: &Path, path: &Path, tree: &mut Tree) -> std::io::Result<()> {
        if fs::symlink_metadata(path)?.is_dir() {
            for entry in fs::read_dir(path)? {
                walk(base, &entry?.path(), tree)?;
            }
        } else {
            let relative = path.strip_prefix(base).unwrap_or(path);
            tree.insert(relative.to_string_lossy().into_owned(), fs::read(path)?);
        }
        Ok(())
    }
    if fs::symlink_metadata(path).is_err() {
        return Ok(None);
    }
    let mut tree = Tree::new();
    walk(path, path, &mut tree)?;
    Ok(Some(tree))
}

fn sidecars(root: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(root)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.contains(".kitling-") {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// Every tree that exists at the artifact or a sidecar, so a test can see whether bytes survive.
fn surviving_trees(root: &Path) -> Result<Vec<Tree>, Box<dyn std::error::Error>> {
    let mut trees = Vec::new();
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path.to_string_lossy().ends_with(".json") {
            continue;
        }
        if let Some(tree) = snapshot(&path)? {
            trees.push(tree);
        }
    }
    Ok(trees)
}

fn holds_tree(root: &Path, tree: Option<&Tree>) -> Result<bool, Box<dyn std::error::Error>> {
    Ok(surviving_trees(root)?
        .iter()
        .any(|candidate| Some(candidate) == tree))
}

fn rendered(directory: bool) -> crate::catalog::TargetArtifact {
    let path = if directory { "SKILL.md" } else { "AGENTS.md" };
    crate::catalog::TargetArtifact {
        root_path: String::new(),
        artifact_relative_path: String::new(),
        primary_relative_path: String::new(),
        directory,
        compatibility: domain::resource::Compatibility::Exact,
        note: String::new(),
        files: vec![crate::catalog::TargetArtifactFile {
            relative_path: path.to_owned(),
            target_relative_path: path.to_owned(),
            content: b"new".to_vec(),
            executable: false,
            media_type: "text/markdown".to_owned(),
        }],
    }
}

/// Creates `case`'s starting artifact under `root`, returning its path.
fn seed(case: Case, root: &Path) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    fs::create_dir_all(root)?;
    let artifact = root.join(if case.directory { "skill" } else { "AGENTS.md" });
    if case.had_current {
        if case.directory {
            fs::create_dir(&artifact)?;
            fs::write(artifact.join("SKILL.md"), b"old")?;
            fs::write(artifact.join("notes.md"), b"old notes")?;
        } else {
            fs::write(&artifact, b"old")?;
        }
    }
    Ok(artifact)
}

/// The steps an uninterrupted apply of `case` passes. A crash "after" any other step is just a
/// finished apply.
fn reached_steps(case: Case) -> Result<Vec<&'static str>, Box<dyn std::error::Error>> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("root");
    let artifact = seed(case, &root)?;
    let current = inspect_artifact(&root, &artifact)?;
    crash::NO_EXCHANGE.set(!case.exchange);
    crash::REACHED.take();
    let applied = apply_rendered(&root, &artifact, &rendered(case.directory), &current);
    crash::NO_EXCHANGE.set(false);
    applied?;
    let reached = crash::REACHED.take();
    Ok(STEPS
        .into_iter()
        .filter(|step| reached.contains(step))
        .collect())
}

/// What one crash and recovery found.
struct Outcome {
    /// Every problem, joined; empty when the run ended in one whole tree.
    problems: String,
    /// The crash points the (first) recovery passed.
    recovery_points: Vec<&'static str>,
}

/// Runs one crash and one recovery. Returns `None` when the step is not on this case's path.
fn crash_and_recover(
    case: Case,
    step: &'static str,
    recovery: Recovery,
    recovery_crash: Option<&'static str>,
) -> Result<Option<Outcome>, Box<dyn std::error::Error>> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("root");
    let artifact = seed(case, &root)?;
    let old = snapshot(&artifact)?;
    let current = inspect_artifact(&root, &artifact)?;
    let rendered = rendered(case.directory);
    let current_fingerprint = target_fingerprint(&current);
    let desired_fingerprint =
        target_fingerprint(&crate::workflow::desired_entries(&artifact, &rendered)?);
    let new = Some(Tree::from([(
        if case.directory { "SKILL.md" } else { "" }.to_owned(),
        b"new".to_vec(),
    )]));

    crash::AT.set(Some(step));
    // Recovery runs on the same filesystem, so a case without exchange recovers without it too
    // (reset before every return below).
    crash::NO_EXCHANGE.set(!case.exchange);
    let outcome =
        std::panic::catch_unwind(|| apply_rendered(&root, &artifact, &rendered, &current));
    crash::AT.set(None);
    if let Ok(result) = outcome {
        crash::NO_EXCHANGE.set(false);
        result?;
        return Ok(None);
    }

    let recover = || -> Result<_, Box<dyn std::error::Error>> {
        let inspection =
            inspect_transaction(&root, &artifact, &current_fingerprint, &desired_fingerprint)?;
        let recovered = match recovery {
            Recovery::Apply => journal_paths(&artifact)?
                .first()
                .map(|journal| recover_interrupted_apply(&root, journal))
                .transpose(),
            Recovery::Ledger => resolve_transaction(
                &root,
                &artifact,
                &current_fingerprint,
                &desired_fingerprint,
                inspection.plan,
            )
            .map(Some),
        };
        Ok((inspection, recovered))
    };
    let committed = matches!(
        step,
        "committed" | "discard-renamed" | "removed-a-file" | "backup-removed"
    );
    let old_must_survive = case.had_current && !committed;
    let mut problems = Vec::new();
    crash::AT.set(recovery_crash);
    crash::REACHED.take();
    let first = std::panic::catch_unwind(recover);
    crash::AT.set(None);
    let recovery_points = crash::REACHED.take();
    let (inspection, recovered) = if let Ok(result) = first {
        result?
    } else {
        if old_must_survive && !holds_tree(&root, old.as_ref())? {
            problems.push("a crash in recovery lost the old tree".to_owned());
        }
        recover()?
    };
    let after = snapshot(&artifact)?;
    let left = sidecars(&root)?;
    let expected = if committed { &new } else { &old };
    let orphan_stage_allowed = step == "staged";
    if recovered.is_err() || inspection.plan == JournalRecoveryPlan::Review {
        problems.push(format!(
            "no automated exit: recover={recovered:?} plan={:?}",
            inspection.plan
        ));
    }
    if &after != expected {
        problems.push(format!("artifact holds {after:?}, expected {expected:?}"));
    }
    if old_must_survive && !holds_tree(&root, old.as_ref())? {
        problems.push("the old tree no longer exists anywhere".to_owned());
    }
    if !(left.is_empty()
        || orphan_stage_allowed
            && left.iter().all(|name| {
                Path::new(name)
                    .extension()
                    .is_some_and(|extension| extension == "stage")
            }))
    {
        problems.push(format!("sidecars left: {left:?}"));
    }
    crash::NO_EXCHANGE.set(false);
    Ok(Some(Outcome {
        problems: problems.join("; "),
        recovery_points,
    }))
}

/// Crashes `case` after every step it reaches, recovers with `recovery`, and crashes that
/// recovery too at every point it reaches; each run must end in one whole tree. A step or
/// recovery point a run never reaches would behave exactly like a run with no crash there, so
/// the sweep skips it.
fn sweep(recovery: Recovery, case: Case) -> Result<(), Box<dyn std::error::Error>> {
    let mut failures = Vec::new();
    for step in reached_steps(case)? {
        let Some(first) = crash_and_recover(case, step, recovery, None)? else {
            failures.push(format!(
                "{step} was reached without a crash but not with one"
            ));
            continue;
        };
        let mut outcomes = vec![(None, first.problems)];
        for recovery_crash in RECOVERY_CRASHES
            .into_iter()
            .filter(|point| first.recovery_points.contains(point))
        {
            if let Some(outcome) = crash_and_recover(case, step, recovery, Some(recovery_crash))? {
                outcomes.push((Some(recovery_crash), outcome.problems));
            }
        }
        for (recovery_crash, problems) in outcomes {
            if !problems.is_empty() {
                failures.push(format!(
                    "{recovery:?} {case:?} after {step}, recovery crash {recovery_crash:?}: \
                     {problems}"
                ));
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    Ok(())
}

/// One test per recovery path and case, so the test runner sweeps them in parallel.
macro_rules! crash_sweeps {
    ($($name:ident: $recovery:ident, $case:literal;)*) => {$(
        #[cfg(unix)]
        #[test]
        fn $name() -> Result<(), Box<dyn std::error::Error>> {
            sweep(Recovery::$recovery, CASES[$case])
        }
    )*};
}

crash_sweeps! {
    apply_recovery_of_a_directory_replaced_by_exchange: Apply, 0;
    apply_recovery_of_a_directory_replaced_by_renames: Apply, 1;
    apply_recovery_of_a_replaced_file: Apply, 2;
    apply_recovery_of_a_new_directory: Apply, 3;
    apply_recovery_of_a_new_file: Apply, 4;
    ledger_recovery_of_a_directory_replaced_by_exchange: Ledger, 0;
    ledger_recovery_of_a_directory_replaced_by_renames: Ledger, 1;
    ledger_recovery_of_a_replaced_file: Ledger, 2;
    ledger_recovery_of_a_new_directory: Ledger, 3;
    ledger_recovery_of_a_new_file: Ledger, 4;
}

/// Guards the sweep's pruning: every step is on some case's path, so none is skipped everywhere.
#[cfg(unix)]
#[test]
fn every_crash_step_is_reached_by_some_case() -> Result<(), Box<dyn std::error::Error>> {
    let mut unreached: Vec<&str> = STEPS.to_vec();
    for case in CASES {
        let reached = reached_steps(case)?;
        unreached.retain(|step| !reached.contains(step));
    }
    assert!(unreached.is_empty(), "never reached: {unreached:?}");
    Ok(())
}

/// A tree that matches neither recorded fingerprint, here an edit made after the crash, is never
/// removed or overwritten.
#[cfg(unix)]
#[test]
fn a_tree_edited_after_the_crash_is_left_for_review() -> Result<(), Box<dyn std::error::Error>> {
    for step in ["exchanged", "exchange-backed-up", "committed"] {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("root");
        let artifact = root.join("skill");
        fs::create_dir_all(&artifact)?;
        fs::write(artifact.join("SKILL.md"), b"old")?;
        let current = inspect_artifact(&root, &artifact)?;
        crash::AT.set(Some(step));
        let outcome = std::panic::catch_unwind(|| {
            apply_rendered(&root, &artifact, &rendered(true), &current)
        });
        crash::AT.set(None);
        assert!(outcome.is_err(), "{step}");
        fs::write(artifact.join("SKILL.md"), b"edited")?;
        let before = sidecars(&root)?;

        let journal = journal_paths(&artifact)?;
        assert!(
            recover_interrupted_apply(&root, &journal[0]).is_err(),
            "{step}"
        );
        assert_eq!(fs::read(artifact.join("SKILL.md"))?, b"edited", "{step}");
        assert_eq!(sidecars(&root)?, before, "{step}");
        assert!(
            surviving_trees(&root)?
                .iter()
                .any(|tree| tree.get("SKILL.md").map(Vec::as_slice) == Some(b"old".as_slice())),
            "{step}"
        );
    }
    Ok(())
}

/// Once the journal says Committed the replacement is durable. If the new artifact is gone by the
/// time recovery runs, putting the old tree back would undo a finished change: leave it for Review.
#[cfg(unix)]
#[test]
fn a_committed_transaction_is_never_restored() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("root");
    fs::create_dir_all(&root)?;
    let artifact = root.join("AGENTS.md");
    fs::write(&artifact, b"old")?;
    let current = inspect_artifact(&root, &artifact)?;
    crash::AT.set(Some("committed"));
    let outcome =
        std::panic::catch_unwind(|| apply_rendered(&root, &artifact, &rendered(false), &current));
    crash::AT.set(None);
    assert!(outcome.is_err());
    fs::remove_file(&artifact)?;
    let before = sidecars(&root)?;

    let journal = journal_paths(&artifact)?;
    let inspection = inspect_transaction(
        &root,
        &artifact,
        &target_fingerprint(&current),
        &target_fingerprint(&crate::workflow::desired_entries(
            &artifact,
            &rendered(false),
        )?),
    )?;
    assert_eq!(inspection.plan, JournalRecoveryPlan::Review);
    assert!(recover_interrupted_apply(&root, &journal[0]).is_err());
    assert!(!artifact.exists());
    assert_eq!(sidecars(&root)?, before);
    Ok(())
}
