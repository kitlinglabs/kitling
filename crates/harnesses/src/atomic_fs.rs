//! Shared crash-safe atomic file replacement primitives.
//!
//! Writes go to a new sibling temporary file (`O_CREAT | O_EXCL | O_NOFOLLOW`) with a name unique
//! to this process and call, are flushed with `sync_all`, renamed over the destination, and the
//! parent directory is synced so the rename survives power loss. On error the temporary file is
//! removed and the destination is untouched.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Creates a new regular file at `path` with Unix permissions `mode`, refusing existing files and
/// symbolic links (`O_CREAT | O_EXCL | O_NOFOLLOW`).
pub fn create_new_file(path: &Path, mode: u32) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc_o_nofollow())
        .open(path)
}

/// Creates a new private regular file (`0o600`) at `path`, refusing existing files and links.
pub fn create_private_file(path: &Path) -> io::Result<File> {
    create_new_file(path, 0o600)
}

/// Atomically and durably replaces `path` with `bytes` using standard file permissions (`0o644`).
pub fn replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_file_with(path, 0o644, |file| file.write_all(bytes))
}

/// Atomically and durably replaces `path` with `bytes` using private permissions (`0o600`).
pub fn replace_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_private_file_with(path, |file| file.write_all(bytes))
}

/// Atomically and durably replaces `path` with what `write` writes using private permissions
/// (`0o600`).
pub fn replace_private_file_with(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    replace_file_with(path, 0o600, write)
}

/// Atomically and durably replaces `path` with what `write` writes, using Unix permissions `mode`.
///
/// `write` fills a new sibling file whose name is unique to this process and call, so concurrent
/// writers never share one. The temporary file is synced, renamed over `path`, and the parent
/// directory is synced. On failure the temporary file is removed and `path` is untouched.
pub fn replace_file_with(
    path: &Path,
    mode: u32,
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
        let mut file = create_new_file(&temporary, mode)?;
        write(&mut file)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)?;
        sync_directory(parent)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Syncs `directory` so renames and creations inside it are durable across crashes.
pub fn sync_directory(directory: &Path) -> io::Result<()> {
    File::open(directory)?.sync_all()
}

const fn libc_o_nofollow() -> i32 {
    rustix::fs::OFlags::NOFOLLOW.bits().cast_signed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn concurrent_replacements_never_collide_and_honor_mode() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("config.toml");
        let target = path.as_path();
        std::thread::scope(|scope| {
            #[expect(
                clippy::needless_collect,
                reason = "every writer must start before any is joined, so they race"
            )]
            let writers: Vec<_> = (0..8_u8)
                .map(|writer| scope.spawn(move || replace_private_file(target, &[writer; 64])))
                .collect();
            writers.into_iter().try_for_each(|writer| {
                writer
                    .join()
                    .unwrap_or_else(|_| Err(io::Error::other("a writer panicked")))
            })
        })?;
        let metadata = fs::symlink_metadata(target)?;
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        let bytes = fs::read(target)?;
        assert_eq!(bytes.len(), 64);
        assert!(bytes.iter().all(|byte| *byte == bytes[0]));
        Ok(())
    }

    #[test]
    fn failed_write_leaves_existing_file_and_cleans_up_temp() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("spec.toml");
        replace_file(&path, b"original")?;
        let result = replace_file_with(&path, 0o644, |file| {
            file.write_all(b"partial")?;
            Err(io::Error::other("simulated failure"))
        });
        match result {
            Err(error) if error.kind() == io::ErrorKind::Other => {
                assert_eq!(error.to_string(), "simulated failure");
            }
            other => panic!("expected simulated failure error, got {other:?}"),
        }
        assert_eq!(fs::read(&path)?, b"original");
        let entries: Vec<_> = fs::read_dir(folder.path())?.collect::<Result<_, _>>()?;
        assert_eq!(entries.len(), 1);
        Ok(())
    }
}
