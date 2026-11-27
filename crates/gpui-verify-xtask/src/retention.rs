//! Keeps `target/verify` bounded in two tiers. Every run leaves a directory holding its staged
//! runner, a Library copy, its report, and its shots. The runner is staged with an APFS clone,
//! but a rebuild of the target binary leaves the clone as the only owner of the old blocks, so
//! each whole run costs a whole binary. Before it starts, each run keeps the newest runs whole,
//! strips older ones to `report.json` and `out/` (what a person reads afterwards; the report's
//! shot paths point into `out/`), and removes runs past the report limit entirely. A batch of
//! runs therefore never deletes its own earlier reports.

use std::fs;
use std::io;
use std::path::Path;

/// What one run's start does to the earlier run directories under `target/verify`.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct Pruning<'a> {
    /// Runs past the newest whole runs but within the report limit, newest first: each keeps
    /// only its report and shots (see [`strip_run`]).
    pub strip: Vec<&'a str>,
    /// Runs past the report limit, newest first: each is removed entirely.
    pub remove: Vec<&'a str>,
}

/// Plans pruning of the run directories `names` (by name, under `target/verify`): the
/// `keep_full` newest runs stay whole, runs after them up to the `keep_reports` newest are
/// stripped, and the rest are removed. `current` is never stripped or removed. A name that is
/// not a run id (`last-pass`, `gates.json`, `gate-blocks`, anything else) is never touched.
pub fn plan<'a>(
    names: &'a [String],
    keep_full: usize,
    keep_reports: usize,
    current: &str,
) -> Pruning<'a> {
    let mut runs: Vec<(RunStart<'a>, &'a str)> = names
        .iter()
        .filter_map(|name| run_start(name).map(|start| (start, name.as_str())))
        .collect();
    // Newest first.
    runs.sort_unstable_by(|left, right| right.0.cmp(&left.0));
    let mut pruning = Pruning::default();
    for (rank, (_, name)) in runs.into_iter().enumerate() {
        if name == current || rank < keep_full {
            continue;
        }
        if rank < keep_reports {
            pruning.strip.push(name);
        } else {
            pruning.remove.push(name);
        }
    }
    pruning
}

/// Whether `entry` (a name directly inside a run directory) survives [`strip_run`].
fn is_kept_when_stripped(entry: &str) -> bool {
    matches!(entry, "report.json" | "out")
}

/// Whether the run directory `run_dir` holds nothing but what [`strip_run`] keeps.
///
/// # Errors
///
/// Fails when `run_dir` cannot be listed.
pub fn is_stripped(run_dir: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(run_dir)? {
        if !is_kept_when_stripped(&entry?.file_name().to_string_lossy()) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Removes everything in the run directory `run_dir` except `report.json` and `out/`: the
/// staged runner, the sandbox home, the Library copy, and frame captures. A symlink is removed
/// as a link, never followed.
///
/// # Errors
///
/// Fails when `run_dir` cannot be listed or an entry cannot be removed.
pub fn strip_run(run_dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(run_dir)? {
        let entry = entry?;
        if is_kept_when_stripped(&entry.file_name().to_string_lossy()) {
            continue;
        }
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// When a run started, as its id records it: the UTC timestamp, then the process id.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct RunStart<'a> {
    timestamp: &'a str,
    pid: u32,
}

/// The start of a run id `<worktree>-<YYYYMMDDTHHMMSSmmmZ>-<pid>` (see `run_id`), or `None`
/// for any other name.
fn run_start(name: &str) -> Option<RunStart<'_>> {
    let (rest, pid) = name.rsplit_once('-')?;
    let (worktree, timestamp) = rest.rsplit_once('-')?;
    let pid = pid
        .parse()
        .ok()
        .filter(|_| pid.bytes().all(|byte| byte.is_ascii_digit()))?;
    let bytes = timestamp.as_bytes();
    let well_formed = !worktree.is_empty()
        && bytes.len() == 19
        && bytes.get(8) == Some(&b'T')
        && bytes.get(18) == Some(&b'Z')
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 8 | 18) || byte.is_ascii_digit());
    well_formed.then_some(RunStart { timestamp, pid })
}

#[cfg(test)]
mod tests {
    use super::plan;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn only_the_newest_runs_are_kept() {
        let entries = names(&[
            "kitling-20261121T150000000Z-3",
            "kitling-20261121T153011542Z-27291",
            "kitling-20261120T090000000Z-12",
            "kitling-20261121T153921178Z-37972",
        ]);
        let mut removed = plan(&entries, 2, 2, "kitling-20261121T153921178Z-37972").remove;
        removed.sort_unstable();
        assert_eq!(
            removed,
            [
                "kitling-20261120T090000000Z-12",
                "kitling-20261121T150000000Z-3"
            ]
        );
    }

    #[test]
    fn runs_of_other_worktrees_are_ordered_by_time_not_by_name() {
        let entries = names(&[
            "zz-tree-20261101T000000000Z-1",
            "aa-tree-20261121T000000000Z-2",
            "aa-tree-20261122T000000000Z-3",
        ]);
        assert_eq!(
            plan(&entries, 2, 2, "aa-tree-20261122T000000000Z-3").remove,
            ["zz-tree-20261101T000000000Z-1"]
        );
    }

    #[test]
    fn files_and_other_names_are_never_removed() {
        let entries = names(&[
            "last-pass",
            "gates.json",
            "gate-blocks",
            "notes",
            "kitling-not-a-run",
            "kitling-20261121T153921178Z-37972",
        ]);
        assert!(
            plan(&entries, 0, 0, "kitling-20261121T153921178Z-37972")
                .remove
                .is_empty()
        );
    }

    #[test]
    fn the_current_run_is_kept_even_when_it_is_not_among_the_newest() {
        let entries = names(&[
            "kitling-20261121T100000000Z-1",
            "kitling-20261121T110000000Z-2",
            "kitling-20261121T120000000Z-3",
        ]);
        let mut removed = plan(&entries, 1, 1, "kitling-20261121T100000000Z-1").remove;
        removed.sort_unstable();
        assert_eq!(removed, ["kitling-20261121T110000000Z-2"]);
    }

    #[test]
    fn fewer_runs_than_kept_removes_nothing() {
        let entries = names(&[
            "kitling-20261121T100000000Z-1",
            "kitling-20261121T110000000Z-2",
        ]);
        assert!(
            plan(&entries, 10, 10, "kitling-20261121T110000000Z-2")
                .remove
                .is_empty()
        );
    }

    /// Past the newest full runs, a run keeps only what a person reads afterwards (its report
    /// and shots), so a batch of runs never deletes its own earlier reports; past the report
    /// limit it goes entirely. The current run is never touched.
    #[test]
    fn older_runs_keep_their_report_until_the_report_limit() {
        use super::plan;
        let entries = names(&[
            "kitling-20261121T100000000Z-1",
            "kitling-20261121T110000000Z-2",
            "kitling-20261121T120000000Z-3",
            "kitling-20261121T130000000Z-4",
            "kitling-20261121T140000000Z-5",
            "last-pass",
        ]);
        let pruning = plan(&entries, 2, 4, "kitling-20261121T140000000Z-5");
        assert_eq!(
            pruning.strip,
            [
                "kitling-20261121T120000000Z-3",
                "kitling-20261121T110000000Z-2"
            ]
        );
        assert_eq!(pruning.remove, ["kitling-20261121T100000000Z-1"]);
    }

    /// Stripping a run removes its staged runner and sandbox and keeps `report.json` and
    /// `out/`, whose shot paths the report names.
    #[test]
    fn stripping_a_run_keeps_its_report_and_shots() -> std::io::Result<()> {
        use super::strip_run;
        let run = tempfile::tempdir()?;
        let root = run.path();
        for directory in ["home", "data/library", "frames", "out"] {
            std::fs::create_dir_all(root.join(directory))?;
        }
        for file in [
            "kitling-desktop-verify",
            "report.json",
            "out/a.light.compact.png",
            "data/library/workspace.db",
        ] {
            std::fs::write(root.join(file), b"x")?;
        }
        strip_run(root)?;
        let mut left: Vec<String> = walk(root)
            .into_iter()
            .map(|path| {
                path.strip_prefix(root)
                    .unwrap_or(&path)
                    .display()
                    .to_string()
            })
            .collect();
        left.sort_unstable();
        assert_eq!(left, ["out", "out/a.light.compact.png", "report.json"]);
        Ok(())
    }

    fn walk(root: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                found.extend(walk(&path));
            }
            found.push(path);
        }
        found
    }
}
