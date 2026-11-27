//! The disk-space guard run before any build: a cold build (no build directory for this
//! workspace path yet, as in a fresh worktree) needs tens of gigabytes, so it is refused on a
//! nearly full volume instead of failing half way and leaving the disk full.

use std::{
    path::Path,
    process::{Command as ProcessCommand, Stdio},
};

use anyhow::{Context, Result};

use crate::config::DiskGuard;

const GIB: u64 = 1024 * 1024 * 1024;

/// Whether this workspace path has been built before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildDir {
    /// The build directory exists: an incremental build.
    Warm,
    /// No build directory yet: every dependency compiles from scratch.
    Cold,
}

/// What to do before building.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskVerdict {
    Proceed,
    /// Build, but say space is low.
    Warn,
    /// Do not start a cold build.
    Refuse,
}

/// Decides from the free bytes on the build directory's volume.
#[must_use]
pub const fn decide(guard: &DiskGuard, build_dir: BuildDir, free_bytes: u64) -> DiskVerdict {
    match build_dir {
        BuildDir::Cold if free_bytes < guard.cold_build_min_free_gib * GIB => DiskVerdict::Refuse,
        BuildDir::Warm if free_bytes < guard.warm_build_min_free_gib * GIB => DiskVerdict::Warn,
        BuildDir::Cold | BuildDir::Warm => DiskVerdict::Proceed,
    }
}

/// Free bytes on the volume holding `path` (or its nearest existing ancestor), from `df -Pk`.
///
/// # Errors
///
/// Fails when no ancestor exists or `df` cannot be run or read.
pub fn free_bytes(path: &Path) -> Result<u64> {
    let existing = path
        .ancestors()
        .find(|ancestor| ancestor.exists())
        .with_context(|| format!("no existing ancestor of {}", path.display()))?;
    let output = ProcessCommand::new("df")
        .arg("-Pk")
        .arg(existing)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("could not run df")?;
    anyhow::ensure!(output.status.success(), "df failed with {}", output.status);
    parse_df(&String::from_utf8_lossy(&output.stdout))
        .with_context(|| format!("could not read free space for {}", existing.display()))
}

/// The available kilobytes column of `df -Pk` output, in bytes.
fn parse_df(output: &str) -> Result<u64> {
    let line = output.lines().nth(1).context("df printed no volume")?;
    let available = line
        .split_whitespace()
        .nth(3)
        .context("df printed no available column")?;
    let kilobytes: u64 = available
        .parse()
        .with_context(|| format!("df printed {available:?} as available space"))?;
    Ok(kilobytes.saturating_mul(1024))
}

/// Whole gibibytes in `bytes`, for messages.
#[must_use]
pub const fn gib(bytes: u64) -> u64 {
    bytes / GIB
}

#[cfg(test)]
mod tests {
    use super::{BuildDir, DiskVerdict, GIB, decide, parse_df};
    use crate::config::DiskGuard;

    const GUARD: DiskGuard = DiskGuard {
        cold_build_min_free_gib: 40,
        warm_build_min_free_gib: 10,
        cold_build_cost: "about 30 GB",
    };

    #[test]
    fn a_cold_build_needs_room_and_a_warm_one_only_warns() {
        for (build_dir, free, verdict) in [
            (BuildDir::Cold, 39 * GIB, DiskVerdict::Refuse),
            (BuildDir::Cold, 40 * GIB, DiskVerdict::Proceed),
            (BuildDir::Cold, 5 * GIB, DiskVerdict::Refuse),
            (BuildDir::Warm, 39 * GIB, DiskVerdict::Proceed),
            (BuildDir::Warm, 10 * GIB, DiskVerdict::Proceed),
            (BuildDir::Warm, 9 * GIB, DiskVerdict::Warn),
            (BuildDir::Warm, 0, DiskVerdict::Warn),
        ] {
            assert_eq!(
                decide(&GUARD, build_dir, free),
                verdict,
                "{build_dir:?} {free}"
            );
        }
    }

    #[test]
    fn reads_the_available_column() -> anyhow::Result<()> {
        let output = "Filesystem 1024-blocks Used Available Capacity Mounted on\n\
                      /dev/disk3s5 482797652 398000000 57671680 88% /System/Volumes/Data\n";
        assert_eq!(parse_df(output)?, 57_671_680 * 1024);
        assert!(parse_df("Filesystem\n").is_err());
        Ok(())
    }
}
