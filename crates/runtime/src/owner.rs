//! Process-lifetime exclusive ownership of a Library.
//!
//! Exactly one Kitling runtime (the desktop app or a command-line host) may own a Library at a
//! time. Ownership is an advisory exclusive lock on `<library root>/.kitling-runtime.lock`, held
//! for as long as the returned [`OwnerGuard`] lives. The operating system releases the lock when
//! the guard is dropped or the owning process exits, so a crashed owner never strands a Library.

use engine::ids::LibraryLocation;
use std::{
    fs::{File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
};

/// File name of the ownership lock inside a Library root.
const OWNER_LOCK_FILE_NAME: &str = ".kitling-runtime.lock";

/// Acquires process-lifetime ownership of Libraries.
pub struct RuntimeOwner;

/// Holds exclusive ownership of one Library until dropped.
#[derive(Debug)]
pub struct OwnerGuard {
    // Dropping the file closes its descriptor, which releases the lock.
    _file: File,
}

/// Why ownership of a Library could not be acquired.
#[derive(Debug, thiserror::Error)]
pub enum AlreadyOwned {
    /// Another runtime, in this process or another one, already owns the Library.
    #[error("the library at {} is already open in another Kitling runtime", .path.display())]
    Held { path: PathBuf },
    /// The lock file could not be opened or locked.
    #[error("the library ownership lock at {} is unavailable: {source}", .path.display())]
    Unavailable {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// A Library this runtime owns, with the identity read while owning it.
#[derive(Debug)]
pub struct OwnedLibrary {
    pub location: LibraryLocation,
    pub owner: OwnerGuard,
}

/// Why a Library could not be opened for this runtime.
#[derive(Debug, thiserror::Error)]
pub enum OpenLibraryError {
    #[error(transparent)]
    Owned(#[from] AlreadyOwned),
    #[error(transparent)]
    Library(#[from] storage::LibraryError),
}

impl OpenLibraryError {
    /// Whether a newer Kitling has used the Library, so only updating Kitling opens it.
    #[must_use]
    pub const fn is_from_newer_kitling(&self) -> bool {
        matches!(
            self,
            Self::Library(storage::LibraryError::NewerVersion { .. })
        )
    }
}

impl RuntimeOwner {
    /// Takes exclusive ownership of the Library at `location` without waiting.
    ///
    /// # Errors
    ///
    /// Returns [`AlreadyOwned::Held`] when another runtime owns the Library, and
    /// [`AlreadyOwned::Unavailable`] when the lock file cannot be opened or locked.
    pub fn acquire(location: &LibraryLocation) -> Result<OwnerGuard, AlreadyOwned> {
        Self::acquire_root(&location.root)
    }

    /// Opens the Library at `root` for this runtime: takes ownership without waiting, then creates
    /// it if it is missing, so a runtime that is refused has written nothing but the folder and its
    /// lock file.
    ///
    /// # Errors
    ///
    /// Returns [`OpenLibraryError::Owned`] when ownership cannot be taken and
    /// [`OpenLibraryError::Library`] when the Library cannot be created or read.
    pub fn open(root: &Path) -> Result<OwnedLibrary, OpenLibraryError> {
        std::fs::create_dir_all(root).map_err(|source| storage::LibraryError::Write {
            path: root.to_path_buf(),
            source,
        })?;
        let owner = Self::acquire_root(root)?;
        let location = storage::library_location::resolve_library_location(root)?;
        Ok(OwnedLibrary { location, owner })
    }

    fn acquire_root(root: &Path) -> Result<OwnerGuard, AlreadyOwned> {
        let path = root.join(OWNER_LOCK_FILE_NAME);
        let unavailable = |source| AlreadyOwned::Unavailable {
            path: path.clone(),
            source,
        };
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(unavailable)?;
        match file.try_lock() {
            Ok(()) => Ok(OwnerGuard { _file: file }),
            Err(TryLockError::WouldBlock) => Err(AlreadyOwned::Held { path }),
            Err(TryLockError::Error(source)) => Err(unavailable(source)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AlreadyOwned, OpenLibraryError, RuntimeOwner};
    use std::{
        path::Path,
        process::{Command, Stdio},
        sync::{Arc, Barrier},
        thread,
        time::{Duration, Instant},
    };
    use tempfile::tempdir;

    const CHILD_ROOT_ENV: &str = "KITLING_RUNTIME_OWNER_CHILD_ROOT";
    const CHILD_READY_ENV: &str = "KITLING_RUNTIME_OWNER_CHILD_READY";
    const CHILD_RELEASE_ENV: &str = "KITLING_RUNTIME_OWNER_CHILD_RELEASE";

    /// Runs `attempt` after a guard was dropped, retrying while the lock stays held. A child being
    /// spawned by any test holds duplicates of this process's descriptors until its exec closes
    /// them, and a duplicate briefly keeps a dropped guard's lock alive.
    fn after_release<T>(
        attempt: impl Fn() -> Result<T, OpenLibraryError>,
    ) -> Result<T, OpenLibraryError> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match attempt() {
                Err(OpenLibraryError::Owned(AlreadyOwned::Held { .. }))
                    if Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(5));
                }
                result => return result,
            }
        }
    }

    /// Only the owner may create a Library, so a refused open leaves it untouched.
    #[test]
    fn a_library_owned_elsewhere_is_refused_before_it_is_written()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let _owner = RuntimeOwner::acquire_root(root.path())?;

        let refused = RuntimeOwner::open(root.path());

        assert!(
            matches!(
                refused,
                Err(OpenLibraryError::Owned(AlreadyOwned::Held { .. }))
            ),
            "{refused:?}"
        );
        assert!(
            !root.path().join("workspace.db").exists(),
            "a refused open must not create the database"
        );
        Ok(())
    }

    #[test]
    fn opening_creates_a_new_library_and_owns_it() -> Result<(), Box<dyn std::error::Error>> {
        let parent = tempdir()?;
        let root = parent.path().join("new");

        let opened = RuntimeOwner::open(&root)?;

        assert_eq!(opened.location.root, root);
        assert!(matches!(
            RuntimeOwner::open(&root),
            Err(OpenLibraryError::Owned(AlreadyOwned::Held { .. }))
        ));
        let id = opened.location.id.clone();
        drop(opened);
        assert_eq!(after_release(|| RuntimeOwner::open(&root))?.location.id, id);
        Ok(())
    }

    /// Every thread keeps what it got until all have finished, so no lock is released during the
    /// race: the first to lock is the only owner, and it alone touches the database.
    #[test]
    fn simultaneous_opens_of_a_new_library_have_exactly_one_owner()
    -> Result<(), Box<dyn std::error::Error>> {
        const OPENERS: usize = 4;
        let parent = tempdir()?;
        for round in 0..5 {
            let root = parent.path().join(format!("new-{round}"));
            let start = Arc::new(Barrier::new(OPENERS));
            let openers = (0..OPENERS)
                .map(|_| {
                    let (root, start) = (root.clone(), Arc::clone(&start));
                    thread::spawn(move || {
                        start.wait();
                        RuntimeOwner::open(&root)
                    })
                })
                .collect::<Vec<_>>();
            let mut owners = Vec::new();
            for opener in openers {
                match opener.join().map_err(|_| "an opener panicked")? {
                    Ok(owned) => owners.push(owned),
                    Err(OpenLibraryError::Owned(AlreadyOwned::Held { .. })) => {}
                    Err(other) => return Err(other.into()),
                }
            }
            assert_eq!(owners.len(), 1, "round {round}");
            let id = owners[0].location.id.clone();
            drop(owners);
            assert_eq!(after_release(|| RuntimeOwner::open(&root))?.location.id, id);
        }
        Ok(())
    }

    #[test]
    fn a_second_owner_in_the_same_process_is_refused_until_the_first_drops()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let guard = RuntimeOwner::acquire_root(root.path())?;
        assert!(matches!(
            RuntimeOwner::acquire_root(root.path()),
            Err(AlreadyOwned::Held { .. })
        ));
        drop(guard);
        assert!(after_release(|| Ok(RuntimeOwner::acquire_root(root.path())?)).is_ok());
        Ok(())
    }

    /// A runtime holding the lock keeps the Library owned while any reference to it lives.
    #[test]
    fn a_runtime_releases_ownership_with_its_last_reference()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let library = root.path().join("library");
        std::fs::create_dir_all(&library)?;
        let location = storage::library_location::resolve_library_location(&library)?;
        let runtime = std::sync::Arc::new(
            crate::library::LibraryRuntime::open(
                location.clone(),
                harnesses::configuration::HarnessConfiguration::default(),
                harnesses::inventory::HarnessEnvironment::for_home(root.path().join("home")),
            )?
            .with_owner(RuntimeOwner::acquire(&location)?),
        );
        assert!(runtime.is_owner());
        let session = std::sync::Arc::clone(&runtime);
        drop(runtime);
        assert!(matches!(
            RuntimeOwner::acquire(&location),
            Err(AlreadyOwned::Held { .. })
        ));
        drop(session);
        assert!(after_release(|| Ok(RuntimeOwner::acquire(&location)?)).is_ok());
        Ok(())
    }

    #[test]
    fn another_process_cannot_own_a_library_this_process_owns()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let ready = root.path().join("child-ready");
        let release = root.path().join("child-release");
        let mut child = Command::new(std::env::current_exe()?)
            .arg("--exact")
            .arg("--ignored")
            .arg("owner::tests::owner_lock_holder_child")
            .arg("--nocapture")
            .env(CHILD_ROOT_ENV, root.path())
            .env(CHILD_READY_ENV, &ready)
            .env(CHILD_RELEASE_ENV, &release)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready.exists() && Instant::now() < deadline {
            if child.try_wait()?.is_some() {
                return Err("owner child exited before acquiring the lock".into());
            }
            thread::sleep(Duration::from_millis(10));
        }
        if !ready.exists() {
            let _ = child.kill();
            return Err("owner child did not become ready".into());
        }

        let contended = RuntimeOwner::acquire_root(root.path());
        std::fs::write(&release, b"release")?;
        let status = child.wait()?;
        assert!(status.success());
        assert!(matches!(contended, Err(AlreadyOwned::Held { .. })));
        // The child's exit released its lock.
        assert!(RuntimeOwner::acquire_root(root.path()).is_ok());
        Ok(())
    }

    /// The lock-holding child process; only the test above runs it, with `--ignored`.
    #[test]
    #[ignore = "spawned by another_process_cannot_own_a_library_this_process_owns"]
    fn owner_lock_holder_child() -> Result<(), Box<dyn std::error::Error>> {
        let Some(root) = std::env::var_os(CHILD_ROOT_ENV) else {
            return Ok(());
        };
        let ready = std::env::var_os(CHILD_READY_ENV).ok_or("missing child ready path")?;
        let release = std::env::var_os(CHILD_RELEASE_ENV).ok_or("missing child release path")?;
        let _guard = RuntimeOwner::acquire_root(Path::new(&root))?;
        std::fs::write(&ready, b"ready")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !Path::new(&release).exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        if !Path::new(&release).exists() {
            return Err("parent did not release the owner child".into());
        }
        Ok(())
    }
}
