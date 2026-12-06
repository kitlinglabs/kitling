use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

pub fn repo_root() -> Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .context("xtask manifest is not inside a repository root")
}

pub fn ensure_file(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("required file is missing: {}", path.display()))?;
    if !metadata.file_type().is_file() {
        bail!("required path is not a regular file: {}", path.display());
    }
    Ok(())
}

pub fn ensure_dir(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("required directory is missing: {}", path.display()))?;
    if !metadata.file_type().is_dir() {
        bail!("required path is not a directory: {}", path.display());
    }
    Ok(())
}

pub fn copy_file(source: &Path, destination: &Path) -> Result<()> {
    ensure_file(source)?;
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

pub fn copy_tree(source: &Path, destination: &Path) -> Result<()> {
    ensure_dir(source)?;
    fs::create_dir_all(destination)
        .with_context(|| format!("could not create {}", destination.display()))?;
    for entry in
        fs::read_dir(source).with_context(|| format!("could not read {}", source.display()))?
    {
        let entry =
            entry.with_context(|| format!("could not read entry in {}", source.display()))?;
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        let file_type = entry
            .file_type()
            .with_context(|| format!("could not inspect {}", source_path.display()))?;
        if file_type.is_symlink() {
            bail!(
                "resource tree contains an unsupported symlink: {}",
                source_path.display()
            );
        }
        if file_type.is_dir() {
            copy_tree(&source_path, &destination_path)?;
        } else if file_type.is_file() {
            copy_file(&source_path, &destination_path)?;
        } else {
            bail!(
                "resource tree contains an unsupported file: {}",
                source_path.display()
            );
        }
    }
    Ok(())
}

pub fn remove_directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() {
                bail!(
                    "refusing to remove non-directory bundle path: {}",
                    path.display()
                );
            }
            fs::remove_dir_all(path)
                .with_context(|| format!("could not remove stale {}", path.display()))?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("could not inspect stale {}", path.display()));
        }
    }
    Ok(())
}

pub fn remove_file(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                bail!(
                    "refusing to remove non-file archive path: {}",
                    path.display()
                );
            }
            fs::remove_file(path)
                .with_context(|| format!("could not remove stale {}", path.display()))?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("could not inspect stale {}", path.display()));
        }
    }
    Ok(())
}

pub fn command_available(command: &str) -> bool {
    let Some(path) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&path).any(|directory| {
        let candidate = directory.join(command);
        fs::metadata(candidate).is_ok_and(|metadata| metadata.is_file())
    })
}

#[cfg(test)]
mod tests {
    use super::{ensure_dir, ensure_file, remove_file};
    use std::fs;

    #[test]
    fn filesystem_validation_rejects_wrong_kinds() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let file = temp.path().join("file");
        let directory = temp.path().join("directory");
        fs::write(&file, "ok")?;
        fs::create_dir(&directory)?;

        ensure_file(&file)?;
        ensure_dir(&directory)?;
        assert_eq!(
            ensure_file(&directory).err().map(|error| error.to_string()),
            Some(format!(
                "required path is not a regular file: {}",
                directory.display()
            ))
        );
        assert_eq!(
            ensure_dir(&file).err().map(|error| error.to_string()),
            Some(format!(
                "required path is not a directory: {}",
                file.display()
            ))
        );
        Ok(())
    }

    #[test]
    fn removing_a_missing_file_is_safe_and_idempotent() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        remove_file(&temp.path().join("missing.zip"))?;
        Ok(())
    }
}
