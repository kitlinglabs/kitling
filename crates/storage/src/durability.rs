//! Submit each inode to the filesystem, then flush the device once at a publication boundary.
//!
//! On macOS `File::sync_all` also performs `F_FULLFSYNC`, which flushes the device's preceding
//! writes. Issuing it for every staged file repeats that expensive device barrier unnecessarily.

use std::fs::{self, File};
use std::io;
use std::path::Path;

pub(crate) fn sync_file(file: &File) -> io::Result<()> {
    #[cfg(unix)]
    {
        rustix::fs::fsync(file).map_err(io::Error::from)
    }
    #[cfg(not(unix))]
    {
        file.sync_all()
    }
}

pub(crate) fn sync_directory(path: &Path) -> io::Result<()> {
    sync_file(&File::open(path)?)
}

/// Synchronize every newly created directory, children before their parents.
pub(crate) fn sync_directory_tree(path: &Path) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "staged directory contains a symlink",
            ));
        }
        if kind.is_dir() {
            sync_directory_tree(&entry.path())?;
        }
    }
    sync_directory(path)
}

/// Complete previously submitted file and directory writes before authority is published.
pub(crate) fn full_sync_directory(path: &Path) -> io::Result<()> {
    let directory = File::open(path)?;
    if relaxed_device_flush() {
        return sync_file(&directory);
    }
    directory.sync_all()
}

/// Whether this process replaces device flushes (`F_FULLFSYNC`) with a plain `fsync`.
///
/// Only debug builds started with `KITLING_TEST_RELAXED_DURABILITY=1` do, which
/// `.cargo/config.toml` sets for processes cargo runs (tests). Crash tests inject crashes as
/// panics, so none can observe the device flush, while on macOS it serializes every parallel
/// test on the drive. Release builds always flush. Harnesses has the same switch
/// (`filesystem::confinement`).
#[cfg(debug_assertions)]
fn relaxed_device_flush() -> bool {
    static RELAXED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *RELAXED.get_or_init(|| {
        std::env::var_os("KITLING_TEST_RELAXED_DURABILITY").is_some_and(|value| value == "1")
    })
}

#[cfg(not(debug_assertions))]
const fn relaxed_device_flush() -> bool {
    false
}

#[cfg(test)]
mod tests {
    /// Guards the suite's speed: cargo must hand tests the relaxed switch (`.cargo/config.toml`).
    #[test]
    fn tests_run_with_relaxed_device_flushes() {
        assert!(super::relaxed_device_flush());
    }
}
