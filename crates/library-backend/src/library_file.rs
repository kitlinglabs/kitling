//! The Library file: a whole Library as one `.kitling-library` gzip tarball of a portable
//! package folder.
//!
//! Import reads the file with the same entry checks as a Kitling pick archive, and the Library
//! must have no Resources or sources.

use flate2::{Compression, write::GzEncoder};
use std::fs::{self, File};
use std::io::{self, BufWriter, Write as _};
use std::path::{Path, PathBuf};
use storage::authoring::{LibraryImport, export_portable_package, import_portable_package};
use uuid::Uuid;

use super::SqliteLibraryBackendError;

const TOP_FOLDER: &str = "kitling-library";

const NOT_A_LIBRARY_FILE: &str = "This file is not a Kitling Library file, or it is damaged.";

const LIBRARY_TOO_LARGE: &str =
    "This Library is too large for one Library file, so nothing was saved.";

struct Scratch(PathBuf);

impl Scratch {
    fn new(purpose: &str) -> Result<Self, SqliteLibraryBackendError> {
        let path = std::env::temp_dir().join(format!("kitling-{purpose}-{}", Uuid::new_v4()));
        fs::create_dir(&path).map_err(|error| io_failure("create a temporary folder", &error))?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            tracing::warn!(path = %self.0.display(), %error, "temporary folder was not removed");
        }
    }
}

fn io_failure(action: &str, error: &io::Error) -> SqliteLibraryBackendError {
    SqliteLibraryBackendError::LibraryFile(format!("Could not {action}: {error}"))
}

pub fn export_library_file(
    data_root: &Path,
    destination: &Path,
) -> Result<(), SqliteLibraryBackendError> {
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| SqliteLibraryBackendError::LibraryFile("Choose a file name.".into()))?;
    if let (Ok(root), Ok(folder)) = (fs::canonicalize(data_root), fs::canonicalize(parent))
        && folder.starts_with(&root)
    {
        return Err(SqliteLibraryBackendError::LibraryFile(
            "Save the Library file outside the Library's own folder.".into(),
        ));
    }
    let scratch = Scratch::new("export")?;
    let package = scratch.0.join(TOP_FOLDER);
    export_portable_package(data_root, &package)?;
    let partial = parent.join(format!(".{name}.{}.tmp", Uuid::new_v4()));
    let saved = pack(&scratch.0, &package, &partial)
        .map_err(|error| io_failure("save the Library file", &error))
        .and_then(|()| check_import_reads(&partial))
        .and_then(|()| {
            fs::rename(&partial, destination)
                .map_err(|error| io_failure("save the Library file", &error))
        });
    if saved.is_err() {
        let _ = fs::remove_file(&partial);
    }
    saved
}

/// Refuses a file Import would refuse, while the Library it came from is still here.
fn check_import_reads(file: &Path) -> Result<(), SqliteLibraryBackendError> {
    let reader = File::open(file).map_err(|error| io_failure("check the Library file", &error))?;
    harnesses::upstream_archive::check_library_archive(io::BufReader::new(reader)).map_err(
        |refusal| {
            if refusal.is_size_limit() {
                SqliteLibraryBackendError::LibraryFile(LIBRARY_TOO_LARGE.into())
            } else {
                io_failure("save the Library file", &io::Error::other(refusal))
            }
        },
    )
}

fn pack(base: &Path, package: &Path, file: &Path) -> io::Result<()> {
    let output = File::options().write(true).create_new(true).open(file)?;
    let mut builder = tar::Builder::new(GzEncoder::new(
        BufWriter::new(output),
        Compression::default(),
    ));
    builder.follow_symlinks(false);
    let mut folders = vec![package.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let mut entries = fs::read_dir(&folder)?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let path = entry.path();
            let relative = path
                .strip_prefix(base)
                .map_err(|_| io::Error::other("package entry outside its folder"))?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                folders.push(path);
            } else if kind.is_file() {
                builder.append_path_with_name(&path, relative)?;
            } else {
                return Err(io::Error::other("package holds a link or special file"));
            }
        }
    }
    let encoder = builder.into_inner()?;
    let output = encoder.finish()?;
    let output = output
        .into_inner()
        .map_err(io::IntoInnerError::into_error)?;
    output.sync_all()
}

pub fn import_library_file(
    data_root: &Path,
    file: &Path,
) -> Result<LibraryImport, SqliteLibraryBackendError> {
    let reader = File::open(file).map_err(|error| io_failure("open the Library file", &error))?;
    let files = harnesses::upstream_archive::read_library_archive(io::BufReader::new(reader))
        .map_err(|refusal| {
            tracing::info!(%refusal, "Library file refused");
            SqliteLibraryBackendError::LibraryFile(NOT_A_LIBRARY_FILE.into())
        })?;
    let scratch = Scratch::new("import")?;
    let package = scratch.0.join(TOP_FOLDER);
    for entry in files {
        // The archive reader checked every path: plain, relative, and without `..`.
        let path = package.join(&entry.path);
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)
                .map_err(|error| io_failure("unpack the Library file", &error))?;
        }
        write_file(&path, &entry.content, entry.executable)
            .map_err(|error| io_failure("unpack the Library file", &error))?;
    }
    Ok(import_portable_package(data_root, &package)?)
}

fn write_file(path: &Path, content: &[u8], executable: bool) -> io::Result<()> {
    let mut file = File::options().write(true).create_new(true).open(path)?;
    file.write_all(content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(if executable {
            0o755
        } else {
            0o644
        }))?;
    }
    Ok(())
}
