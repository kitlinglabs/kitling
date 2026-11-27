//! Private, user-owned files and directories: the IPC socket directory, the git cache, and its
//! lock files share these checks.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Whether `metadata` belongs to the user this process runs as.
pub fn owned_by_user(metadata: &fs::Metadata) -> bool {
    metadata.uid() == rustix::process::getuid().as_raw()
}

/// Readies a private directory: a missing one is created owner-only (0700, with any missing
/// parents); an existing one is used only when it is a real directory (not a link) owned by this
/// user with no group or other permissions. It is never re-permissioned, since it may be any
/// directory an override points into.
///
/// # Errors
///
/// Returns an I/O error naming `purpose` when the directory cannot be created or is not private.
pub fn private_directory(directory: &Path, purpose: &str) -> io::Result<fs::Metadata> {
    if let Err(error) = fs::symlink_metadata(directory) {
        if error.kind() != io::ErrorKind::NotFound {
            return Err(error);
        }
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)?;
    }
    let metadata = fs::symlink_metadata(directory)?;
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a directory", directory.display()),
        ));
    }
    if !owned_by_user(&metadata) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is owned by another user", directory.display()),
        ));
    }
    if metadata.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} is reachable by other users; {purpose} needs a private (0700) directory, and \
                 Kitling does not change permissions it did not set",
                directory.display()
            ),
        ));
    }
    Ok(metadata)
}

/// Creates a new file 0600 at `path` for writing, refusing a link or anything already there
/// (`O_NOFOLLOW | O_CREAT | O_EXCL`).
///
/// # Errors
///
/// Returns an I/O error when something exists at `path` or it cannot be created.
pub fn create_private_file(path: &Path) -> io::Result<File> {
    let no_follow = i32::try_from(rustix::fs::OFlags::NOFOLLOW.bits())
        .map_err(|_| io::Error::other("O_NOFOLLOW does not fit an open flag"))?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(no_follow)
        .open(path)
}

/// Opens (creating 0600) a regular file this user owns, never following a link at `path`. The
/// owner and type are checked on the opened file, so nothing can be swapped in between.
///
/// # Errors
///
/// Returns an I/O error when `path` is a link, not a regular file, or owned by another user.
pub fn open_private_file(path: &Path) -> io::Result<File> {
    let no_follow = i32::try_from(rustix::fs::OFlags::NOFOLLOW.bits())
        .map_err(|_| io::Error::other("O_NOFOLLOW does not fit an open flag"))?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(no_follow)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || !owned_by_user(&metadata) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a file owned by this user", path.display()),
        ));
    }
    Ok(file)
}

/// Atomically and durably replaces `path` with `bytes`, owner-only (see
/// [`replace_file_with`]).
///
/// # Errors
///
/// Returns an I/O error when the file cannot be written or renamed into place.
pub fn replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_file_with(path, |file| file.write_all(bytes))
}

/// Atomically and durably replaces `path` with what `write` writes.
///
/// `write` fills a new 0600 sibling ([`create_private_file`]: never a link or an existing
/// file) whose name is unique to this process and call, so concurrent writers never share one.
/// It is synced, renamed over `path`, and the directory synced so the rename survives a crash.
/// On failure the temporary file is removed and `path` is untouched.
///
/// # Errors
///
/// Returns an I/O error when `path` has no parent or file name, or the file cannot be written
/// or renamed into place.
pub fn replace_file_with(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a file path", path.display()),
        ));
    };
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let temporary = parent.join(format!(
        ".{}.{}-{}.tmp",
        name.to_string_lossy(),
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = create_private_file(&temporary)?;
        write(&mut file)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)?;
        File::open(parent)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn concurrent_replacements_of_one_file_all_land_private() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("record");
        let target = path.as_path();
        std::thread::scope(|scope| {
            #[expect(
                clippy::needless_collect,
                reason = "every writer must start before any is joined, so they race"
            )]
            let writers: Vec<_> = (0..8_u8)
                .map(|writer| scope.spawn(move || replace_file(target, &[writer; 64])))
                .collect();
            writers.into_iter().try_for_each(|writer| {
                writer
                    .join()
                    .unwrap_or_else(|_| Err(io::Error::other("a writer panicked")))
            })
        })?;
        let written = fs::read(&path)?;
        assert_eq!(written.len(), 64);
        assert!(written.iter().all(|byte| *byte == written[0]));
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            fs::read_dir(folder.path())?.count(),
            1,
            "no temporary file is left"
        );
        Ok(())
    }

    #[test]
    fn a_failed_write_leaves_the_file_and_no_temporary() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("record");
        replace_file(&path, b"kept")?;
        let failed = replace_file_with(&path, |_| Err(io::Error::other("full")));
        assert!(failed.is_err());
        assert_eq!(fs::read(&path)?, b"kept");
        assert_eq!(fs::read_dir(folder.path())?.count(), 1);
        Ok(())
    }
}
