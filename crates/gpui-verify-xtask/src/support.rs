//! File helpers: copies, removal, and JSON writes that never leave a half-written file.

use anyhow::{Context, Result, bail};
use std::{fs, io::Write as _, path::Path};
use tempfile::NamedTempFile;

use crate::{EXIT_INVALID_ARTIFACT, failure};

/// Copies one regular file, creating the destination's parent.
///
/// # Errors
///
/// Fails when `source` is not a regular file or cannot be copied.
pub fn copy_file(source: &Path, destination: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(source)
        .with_context(|| format!("required file is missing: {}", source.display()))?;
    if !metadata.file_type().is_file() {
        bail!("required path is not a regular file: {}", source.display());
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    fs::copy(source, destination).with_context(|| {
        format!(
            "could not copy {} to {}",
            source.display(),
            destination.display()
        )
    })?;
    Ok(())
}

/// Removes a regular file if it exists.
///
/// # Errors
///
/// Fails when `path` is not a regular file or cannot be removed.
pub fn remove_file(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                bail!("refusing to remove non-file path: {}", path.display());
            }
            fs::remove_file(path)
                .with_context(|| format!("could not remove stale {}", path.display()))?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("could not inspect {}", path.display()));
        }
    }
    Ok(())
}

/// Writes `value` as pretty JSON at `path`, refusing to replace an existing file: reports are
/// immutable.
///
/// The write goes through a synced temporary sibling, and the refusal is decided by the final
/// rename itself, so a concurrent writer can't slip in between a check and the write.
///
/// # Errors
///
/// Returns an artifact failure when `path` exists or has no parent, and an I/O error otherwise.
pub fn write_json_atomic<T: serde::Serialize>(path: &Path, value: &T) -> Result<()> {
    match synced_temporary(path, value)?.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => Err(failure(
            EXIT_INVALID_ARTIFACT,
            "refusing to overwrite an existing artifact",
        )),
        Err(error) => {
            Err(error.error).with_context(|| format!("could not write {}", path.display()))
        }
    }
}

/// Writes `value` as pretty JSON through a synced temporary sibling, replacing `path`.
///
/// # Errors
///
/// Returns an artifact failure when `path` has no parent, and an I/O error otherwise.
pub fn write_json_replacing<T: serde::Serialize>(path: &Path, value: &T) -> Result<()> {
    synced_temporary(path, value)?
        .persist(path)
        .map(drop)
        .map_err(|error| error.error)
        .with_context(|| format!("could not write {}", path.display()))
}

/// `value` as pretty JSON in a synced, uniquely named temporary file beside `path`, so writers of
/// the same path never share a temporary. Dropping it unpersisted removes it.
fn synced_temporary<T: serde::Serialize>(path: &Path, value: &T) -> Result<NamedTempFile> {
    let Some(parent) = path.parent().filter(|_| path.file_name().is_some()) else {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "artifact path has no parent",
        ));
    };
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
    let bytes = serde_json::to_vec_pretty(value)?;
    let mut file = NamedTempFile::new_in(parent)
        .with_context(|| format!("could not create a temporary file in {}", parent.display()))?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

/// Lowercase hex SHA-256 of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    use sha2::Digest as _;
    format!("{:x}", sha2::Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::{write_json_atomic, write_json_replacing};
    use crate::{EXIT_INVALID_ARTIFACT, exit_code};

    fn names(folder: &std::path::Path) -> std::io::Result<Vec<String>> {
        let mut names = std::fs::read_dir(folder)?
            .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
            .collect::<std::io::Result<Vec<_>>>()?;
        names.sort();
        Ok(names)
    }

    #[test]
    fn an_immutable_write_refuses_an_existing_file_and_leaves_no_temporary() -> anyhow::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("report.json");
        write_json_atomic(&path, &1)?;
        let refused = write_json_atomic(&path, &2);
        assert_eq!(
            refused.as_ref().map_err(exit_code).err().flatten(),
            Some(i32::from(EXIT_INVALID_ARTIFACT))
        );
        assert_eq!(std::fs::read_to_string(&path)?, "1");
        assert_eq!(names(folder.path())?, ["report.json"]);
        Ok(())
    }

    #[test]
    fn a_replacing_write_replaces_and_leaves_no_temporary() -> anyhow::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("gates.json");
        write_json_replacing(&path, &1)?;
        write_json_replacing(&path, &2)?;
        assert_eq!(std::fs::read_to_string(&path)?, "2");
        assert_eq!(names(folder.path())?, ["gates.json"]);
        Ok(())
    }
}
