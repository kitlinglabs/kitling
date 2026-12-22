//! A throwaway copy of a Library to work something out in, such as what Setup would do: the real
//! one is read, never written.

use crate::LibraryError;
use crate::authoring::{NATIVE_CAPSULES_DIR, RESOURCES_DIR};
use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};

const DATABASE_FILE: &str = "workspace.db";

/// Deleted when dropped.
#[derive(Debug)]
pub struct ScratchLibrary {
    root: PathBuf,
}

impl ScratchLibrary {
    /// Copies the Library at `library` into a new folder of `parent`.
    pub fn of(library: &Path, parent: &Path) -> Result<Self, LibraryError> {
        let scratch = Self {
            root: parent.join(format!("kitling-preview-{}", uuid::Uuid::new_v4())),
        };
        let written = |source| LibraryError::Write {
            path: scratch.root.clone(),
            source,
        };
        std::fs::create_dir_all(parent).map_err(written)?;
        std::fs::create_dir(&scratch.root).map_err(written)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&scratch.root, std::fs::Permissions::from_mode(0o700))
                .map_err(written)?;
        }
        let database = library.join(DATABASE_FILE);
        if database.exists() {
            Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .and_then(|connection| {
                    connection.execute(
                        "VACUUM INTO ?1",
                        [scratch.root.join(DATABASE_FILE).to_string_lossy()],
                    )
                })
                .map_err(|error| {
                    LibraryError::Invalid(format!("could not copy the Library index: {error}"))
                })?;
        }
        for folder in [
            RESOURCES_DIR,
            crate::library_store::REVISIONS_DIR,
            NATIVE_CAPSULES_DIR,
        ] {
            let from = library.join(folder);
            if from.exists() {
                crate::item_copy::copy_quickly(&from, &scratch.root.join(folder))
                    .map_err(|source| LibraryError::Read { path: from, source })?;
            }
        }
        Ok(scratch)
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for ScratchLibrary {
    fn drop(&mut self) {
        if let Err(error) = crate::item_copy::remove(&self.root) {
            tracing::warn!(%error, "could not remove a throwaway Library copy");
        }
    }
}
