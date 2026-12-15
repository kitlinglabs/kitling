//! Confined, durable filesystem helpers used by authoring transactions.

use super::AuthoringError;
use super::validation::validate_relative_path;
use domain::digest::sha256_hex;
use domain::errors::ValidationError;
use std::fs;
use std::fs::{File, OpenOptions};
use std::io::Read as _;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

pub(super) fn confined_capsule_path(
    root: &Path,
    relative_path: &str,
) -> Result<PathBuf, AuthoringError> {
    validate_relative_path(relative_path)?;
    let mut path = root.to_path_buf();
    for component in Path::new(relative_path).components() {
        let Component::Normal(component) = component else {
            return Err(AuthoringError::RecoveryRequired(format!(
                "unsafe capsule path {relative_path:?}"
            )));
        };
        path.push(component);
        reject_symlink(&path)?;
    }
    Ok(path)
}

pub(super) fn file_is_executable(metadata: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

pub(super) fn ensure_directory(path: &Path) -> Result<(), AuthoringError> {
    reject_symlink(path)?;
    fs::create_dir_all(path).map_err(|source| io_error("create directory", path, source))?;
    reject_symlink(path)?;
    let metadata =
        fs::metadata(path).map_err(|source| io_error("inspect directory", path, source))?;
    if metadata.is_dir() {
        Ok(())
    } else {
        Err(AuthoringError::RecoveryRequired(format!(
            "{} is not a directory",
            path.display()
        )))
    }
}

pub(super) fn ensure_absent(path: &Path, description: &str) -> Result<(), AuthoringError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(AuthoringError::RecoveryRequired(format!(
            "unexpected {description} at {}",
            path.display()
        ))),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(io_error("inspect transaction path", path, source)),
    }
}

pub(super) fn reject_symlink(path: &Path) -> Result<(), AuthoringError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(AuthoringError::RecoveryRequired(
            format!("refusing to follow symlink at {}", path.display()),
        )),
        Ok(_) => Ok(()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(io_error("inspect path", path, source)),
    }
}

pub(super) fn write_new_file(
    path: &Path,
    bytes: &[u8],
    operation: &'static str,
) -> Result<(), AuthoringError> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|source| io_error(operation, path, source))?;
    file.write_all(bytes)
        .map_err(|source| io_error(operation, path, source))?;
    crate::durability::sync_file(&file).map_err(|source| io_error("sync file", path, source))
}

pub(super) fn sync_directory(path: &Path) -> Result<(), AuthoringError> {
    crate::durability::sync_directory(path)
        .map_err(|source| io_error("sync directory", path, source))
}

pub(super) fn barrier_sync_directory(path: &Path) -> Result<(), AuthoringError> {
    crate::durability::barrier_sync_directory(path)
        .map_err(|source| io_error("order directory writes", path, source))
}

pub(super) fn full_sync_directory(path: &Path) -> Result<(), AuthoringError> {
    crate::durability::full_sync_directory(path)
        .map_err(|source| io_error("flush directory", path, source))
}

pub(super) fn read_optional_limited(
    path: &Path,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>, AuthoringError> {
    match File::open(path) {
        Ok(file) => read_from_file_limited(file, path, max_bytes).map(Some),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(io_error("read file", path, source)),
    }
}

pub(super) fn read_limited_authoring(
    path: &Path,
    max_bytes: u64,
) -> Result<Vec<u8>, AuthoringError> {
    let file = File::open(path).map_err(|source| io_error("read file", path, source))?;
    read_from_file_limited(file, path, max_bytes)
}

fn read_from_file_limited(
    file: File,
    path: &Path,
    max_bytes: u64,
) -> Result<Vec<u8>, AuthoringError> {
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|source| io_error("read file", path, source))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max_bytes {
        Err(ValidationError::new("File exceeds the size limit", path.display().to_string()).into())
    } else {
        Ok(bytes)
    }
}

pub(super) fn remove_generated(path: &Path) -> Result<(), AuthoringError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(io_error("inspect generated path", path, source)),
    };
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        fs::remove_dir_all(path)
            .map_err(|source| io_error("remove generated directory", path, source))
    } else {
        fs::remove_file(path).map_err(|source| io_error("remove generated file", path, source))
    }
}

/// Removes the app-owned Resource directory after its canonical bundle and transaction artifacts
/// are gone. `remove_dir` is intentionally non-recursive: an unexpected file is preserved rather
/// than being guessed to belong to `Kitling`.
pub(super) fn remove_empty_resource_root(
    path: &Path,
    resources_root: &Path,
) -> Result<(), AuthoringError> {
    reject_symlink(path)?;
    match fs::remove_dir(path) {
        Ok(()) => sync_directory(resources_root),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) if source.kind() == std::io::ErrorKind::DirectoryNotEmpty => {
            sync_directory(path)
        }
        Err(source) => Err(io_error("remove empty resource directory", path, source)),
    }
}

pub(super) fn digest(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

pub(super) fn io_error(
    operation: &'static str,
    path: &Path,
    source: std::io::Error,
) -> AuthoringError {
    AuthoringError::Io {
        operation,
        path: path.to_path_buf(),
        source,
    }
}
