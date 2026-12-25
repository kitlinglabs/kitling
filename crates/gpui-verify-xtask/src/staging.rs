//! Keeps the runners that runs execute, apart from the build directory.
//!
//! The gates and other agents rebuild `target/debug` while a run is going, so a run executes a
//! copy. macOS scans an executable the first time each new file runs (2–3 s for a 200 MB
//! binary), and Cargo writes a new file on every build, even one with nothing to do. A copy is
//! therefore kept and executed in place by every later run whose build has the same bytes.

use std::{
    fs::{self, File},
    io::{self, BufRead as _, BufReader},
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context, Result};

const STORE: &str = "runners";
/// Written once a copy is complete and again on each use; its time orders the store.
const LAST_USED: &str = "last-used";
const COMPARE_BUFFER: usize = 1 << 20;

/// A copy of the runner just built at `built`, under `verify_dir`, that no later build changes.
///
/// The copy an earlier run made is returned when it has the same bytes. The `retained` most
/// recently used copies stay; older ones are removed.
pub fn stage_runner(built: &Path, verify_dir: &Path, retained: usize) -> Result<PathBuf> {
    let name = built
        .file_name()
        .with_context(|| format!("{} names no file", built.display()))?;
    let store = verify_dir.join(STORE);
    fs::create_dir_all(&store).with_context(|| format!("could not create {}", store.display()))?;
    let kept =
        newest_first(&store).with_context(|| format!("could not list {}", store.display()))?;
    for directory in &kept {
        let runner = directory.join(name);
        // A copy that can't be read (another run is making or removing it) is not a match.
        if directory.join(LAST_USED).is_file() && same_bytes(built, &runner).unwrap_or(false) {
            mark_used(directory)?;
            return Ok(runner);
        }
    }

    let directory = tempfile::Builder::new()
        .prefix("runner-")
        .tempdir_in(&store)
        .with_context(|| format!("could not create a directory in {}", store.display()))?;
    let runner = directory.path().join(name);
    fs::copy(built, &runner).with_context(|| {
        format!(
            "could not stage the runner {} at {}",
            built.display(),
            runner.display()
        )
    })?;
    mark_used(directory.path())?;
    let runner = directory.keep().join(name);
    for old in kept.iter().skip(retained.saturating_sub(1)) {
        if let Err(error) = fs::remove_dir_all(old) {
            eprintln!(
                "verify: could not remove old runner {}: {error}",
                old.display()
            );
        }
    }
    Ok(runner)
}

fn mark_used(directory: &Path) -> Result<()> {
    let marker = directory.join(LAST_USED);
    fs::write(&marker, b"").with_context(|| format!("could not write {}", marker.display()))
}

fn newest_first(store: &Path) -> io::Result<Vec<PathBuf>> {
    let mut directories: Vec<(SystemTime, PathBuf)> = fs::read_dir(store)?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            // A copy without its marker is unfinished; its directory's own time orders it.
            let used = fs::metadata(path.join(LAST_USED)).or_else(|_| entry.metadata());
            Some((used.ok()?.modified().ok()?, path))
        })
        .collect();
    directories.sort_unstable_by(|left, right| right.cmp(left));
    Ok(directories.into_iter().map(|(_, path)| path).collect())
}

fn same_bytes(left: &Path, right: &Path) -> io::Result<bool> {
    let (left, right) = (File::open(left)?, File::open(right)?);
    if left.metadata()?.len() != right.metadata()?.len() {
        return Ok(false);
    }
    let mut left = BufReader::with_capacity(COMPARE_BUFFER, left);
    let mut right = BufReader::with_capacity(COMPARE_BUFFER, right);
    loop {
        let (a, b) = (left.fill_buf()?, right.fill_buf()?);
        let length = a.len().min(b.len());
        if a[..length] != b[..length] {
            return Ok(false);
        }
        if length == 0 {
            return Ok(a.len() == b.len());
        }
        left.consume(length);
        right.consume(length);
    }
}

#[cfg(test)]
mod tests {
    use super::{STORE, stage_runner};
    use std::fs;

    #[test]
    fn a_staged_runner_survives_a_rebuild_of_the_target_binary() -> anyhow::Result<()> {
        let target = tempfile::tempdir()?;
        let built = target.path().join("app");
        fs::write(&built, b"runner with verify")?;

        let staged = stage_runner(&built, target.path(), 2)?;
        fs::write(&built, b"plain app")?;

        assert_eq!(fs::read(&staged)?, b"runner with verify");
        Ok(())
    }

    #[test]
    fn only_a_build_with_the_same_bytes_reuses_a_staged_runner() -> anyhow::Result<()> {
        let target = tempfile::tempdir()?;
        let built = target.path().join("app");
        fs::write(&built, b"build one")?;
        let first = stage_runner(&built, target.path(), 5)?;

        // Same length, other bytes.
        fs::write(&built, b"build two")?;
        let second = stage_runner(&built, target.path(), 5)?;
        assert_ne!(first, second);
        assert_eq!(fs::read(&second)?, b"build two");

        // Cargo writes a new file even when nothing changed.
        fs::remove_file(&built)?;
        fs::write(&built, b"build one")?;
        assert_eq!(stage_runner(&built, target.path(), 5)?, first);
        Ok(())
    }

    #[test]
    fn a_copy_that_was_never_finished_is_not_reused() -> anyhow::Result<()> {
        let target = tempfile::tempdir()?;
        let built = target.path().join("app");
        fs::write(&built, b"runner")?;
        let unfinished = target.path().join(STORE).join("runner-unfinished");
        fs::create_dir_all(&unfinished)?;
        fs::write(unfinished.join("app"), b"runner")?;

        let staged = stage_runner(&built, target.path(), 5)?;

        assert_ne!(staged, unfinished.join("app"));
        Ok(())
    }

    #[test]
    fn the_least_recently_used_runners_are_removed() -> anyhow::Result<()> {
        let target = tempfile::tempdir()?;
        let built = target.path().join("app");
        let mut staged = Vec::new();
        for (build, age) in [("one", 30), ("two", 20), ("three", 10)] {
            fs::write(&built, build)?;
            let runner = stage_runner(&built, target.path(), 3)?;
            let used = std::time::SystemTime::now() - std::time::Duration::from_secs(age);
            fs::File::options()
                .write(true)
                .open(runner.with_file_name(super::LAST_USED))?
                .set_modified(used)?;
            staged.push(runner);
        }
        // Using the oldest again makes it the newest.
        fs::write(&built, "one")?;
        assert_eq!(stage_runner(&built, target.path(), 3)?, staged[0]);

        fs::write(&built, "four")?;
        let fourth = stage_runner(&built, target.path(), 3)?;

        let left: Vec<bool> = staged.iter().map(|runner| runner.is_file()).collect();
        assert_eq!(left, [true, false, true]);
        assert!(fourth.is_file());
        Ok(())
    }
}
