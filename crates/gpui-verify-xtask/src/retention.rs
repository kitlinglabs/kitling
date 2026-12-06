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

#[derive(Debug, Default, Eq, PartialEq)]
pub struct Pruning<'a> {
    pub strip: Vec<&'a str>,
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

fn is_kept_when_stripped(entry: &str) -> bool {
    matches!(entry, "report.json" | "out")
}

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

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct RunStart<'a> {
    timestamp: &'a str,
    pid: u32,
}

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

    struct Case {
        name: &'static str,
        entries: &'static [&'static str],
        keep: (usize, usize),
        current: &'static str,
        strip: &'static [&'static str],
        remove: &'static [&'static str],
    }

    /// Past the newest full runs, a run keeps only what a person reads afterwards (its report
    /// and shots), so a batch of runs never deletes its own earlier reports; past the report
    /// limit it goes entirely. The current run and anything that is not a run are never touched.
    #[test]
    fn older_runs_lose_their_data_then_their_report() {
        for case in [
            Case {
                name: "only the newest runs are kept",
                entries: &[
                    "kitling-20261121T150000000Z-3",
                    "kitling-20261121T153011542Z-27291",
                    "kitling-20261120T090000000Z-12",
                    "kitling-20261121T153921178Z-37972",
                ],
                keep: (2, 2),
                current: "kitling-20261121T153921178Z-37972",
                strip: &[],
                remove: &[
                    "kitling-20261120T090000000Z-12",
                    "kitling-20261121T150000000Z-3",
                ],
            },
            Case {
                name: "other worktrees' runs are ordered by time, not by name",
                entries: &[
                    "zz-tree-20261101T000000000Z-1",
                    "aa-tree-20261121T000000000Z-2",
                    "aa-tree-20261122T000000000Z-3",
                ],
                keep: (2, 2),
                current: "aa-tree-20261122T000000000Z-3",
                strip: &[],
                remove: &["zz-tree-20261101T000000000Z-1"],
            },
            Case {
                name: "files and other names stay",
                entries: &[
                    "last-pass",
                    "gates.json",
                    "gate-blocks",
                    "notes",
                    "kitling-not-a-run",
                    "kitling-20261121T153921178Z-37972",
                ],
                keep: (0, 0),
                current: "kitling-20261121T153921178Z-37972",
                strip: &[],
                remove: &[],
            },
            Case {
                name: "the current run stays when it is not among the newest",
                entries: &[
                    "kitling-20261121T100000000Z-1",
                    "kitling-20261121T110000000Z-2",
                    "kitling-20261121T120000000Z-3",
                ],
                keep: (1, 1),
                current: "kitling-20261121T100000000Z-1",
                strip: &[],
                remove: &["kitling-20261121T110000000Z-2"],
            },
            Case {
                name: "fewer runs than kept",
                entries: &[
                    "kitling-20261121T100000000Z-1",
                    "kitling-20261121T110000000Z-2",
                ],
                keep: (10, 10),
                current: "kitling-20261121T110000000Z-2",
                strip: &[],
                remove: &[],
            },
            Case {
                name: "a run keeps its report until the report limit",
                entries: &[
                    "kitling-20261121T100000000Z-1",
                    "kitling-20261121T110000000Z-2",
                    "kitling-20261121T120000000Z-3",
                    "kitling-20261121T130000000Z-4",
                    "kitling-20261121T140000000Z-5",
                    "last-pass",
                ],
                keep: (2, 4),
                current: "kitling-20261121T140000000Z-5",
                strip: &[
                    "kitling-20261121T110000000Z-2",
                    "kitling-20261121T120000000Z-3",
                ],
                remove: &["kitling-20261121T100000000Z-1"],
            },
        ] {
            let entries = names(case.entries);
            let mut pruning = plan(&entries, case.keep.0, case.keep.1, case.current);
            pruning.strip.sort_unstable();
            pruning.remove.sort_unstable();
            assert_eq!(pruning.strip, case.strip, "{}", case.name);
            assert_eq!(pruning.remove, case.remove, "{}", case.name);
        }
    }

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
