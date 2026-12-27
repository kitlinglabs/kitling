//! Submit each inode to the filesystem and order each phase, the commit included, with a barrier.
//!
//! On macOS `File::sync_all` also performs `F_FULLFSYNC`, which empties the drive's whole write
//! cache and costs milliseconds. A crash-consistent transaction needs its phases in order on the
//! drive, not each one on the platter: `F_BARRIERFSYNC` orders every synced write before it ahead
//! of every write after it, so recovery always finds a whole phase, at a fraction of the cost.
//! Commits are ordered the same way and not flushed: an app or system crash loses nothing, and a
//! power loss or kernel panic may undo the newest commits, each whole. Only a database checkpoint
//! and an export, a file handed to the person, take the full flush.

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

/// Writes a bundle file that must not exist yet: its bytes, then its mode, then one sync for
/// both, since the mode is part of the durable bundle.
pub(crate) fn write_bundle_file(path: &Path, bytes: &[u8], executable: bool) -> io::Result<()> {
    use std::io::Write as _;
    let mut file = File::options().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(if executable {
            0o755
        } else {
            0o644
        }))?;
    }
    sync_file(&file)
}

pub(crate) fn sync_directory(path: &Path) -> io::Result<()> {
    sync_file(&File::open(path)?)
}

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

/// Orders every write synced before this call ahead of every write issued after it, without
/// waiting for the drive to empty its cache (`F_BARRIERFSYNC` on Apple platforms; a plain
/// `fsync` elsewhere). A filesystem that refuses the barrier gets the full device flush.
pub(crate) fn barrier_sync_directory(path: &Path) -> io::Result<()> {
    let directory = File::open(path)?;
    if relaxed_device_flush() {
        return sync_file(&directory);
    }
    #[cfg(target_vendor = "apple")]
    if nix::fcntl::fcntl(&directory, nix::fcntl::FcntlArg::F_BARRIERFSYNC).is_ok() {
        return Ok(());
    }
    directory.sync_all()
}

/// Makes every write issued before this call durable on the device (`F_FULLFSYNC`): the end of
/// an export.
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
pub(crate) fn relaxed_device_flush() -> bool {
    static RELAXED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *RELAXED.get_or_init(|| {
        std::env::var_os("KITLING_TEST_RELAXED_DURABILITY").is_some_and(|value| value == "1")
    })
}

#[cfg(not(debug_assertions))]
pub(crate) const fn relaxed_device_flush() -> bool {
    false
}

#[cfg(test)]
mod tests {
    #[test]
    fn tests_run_with_relaxed_device_flushes() {
        assert!(super::relaxed_device_flush());
    }
}
