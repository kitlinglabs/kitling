//! Deleting a copy that changed in a harness puts it in the Trash, so a wrong click can still be
//! undone.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use harnesses::inventory::HarnessEnvironment;

const MAX_FOLDER_NAMES: u32 = 10_000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Trash {
    /// The person's own Trash (`NSFileManager` on macOS, so no Finder automation prompt). There
    /// is none on other platforms, so a move there fails and the copy stays.
    System,
    Folder(PathBuf),
}

impl Trash {
    /// The system Trash for the process's real harness environment, and a `.Trash` folder in
    /// the home of a hermetic one, so tests and the verify sandbox never reach the person's.
    pub(crate) fn for_environment(environment: &HarnessEnvironment) -> Self {
        environment
            .sandbox_trash_folder()
            .map_or(Self::System, Self::Folder)
    }

    pub(crate) const fn is_available(&self) -> bool {
        match self {
            Self::System => cfg!(target_os = "macos"),
            Self::Folder(_) => true,
        }
    }

    pub(crate) fn move_item(&self, path: &Path) -> io::Result<()> {
        self.move_item_to(path).map(drop)
    }

    /// Moves `path` to the Trash and returns where it is there, so it can be put back.
    pub(crate) fn move_item_to(&self, path: &Path) -> io::Result<PathBuf> {
        match self {
            Self::System => move_to_system_trash(path),
            Self::Folder(folder) => move_into_folder(folder, path),
        }
    }
}

#[cfg(target_os = "macos")]
fn move_to_system_trash(path: &Path) -> io::Result<PathBuf> {
    use objc2_foundation::{NSFileManager, NSURL};
    let url = NSURL::from_file_path(path).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the path cannot be named as a file URL",
        )
    })?;
    let mut resulting = None;
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, Some(&mut resulting))
        .map_err(|error| io::Error::other(error.localizedDescription().to_string()))?;
    resulting
        .and_then(|url| url.to_file_path())
        .ok_or_else(|| io::Error::other("the Trash did not say where the item went"))
}

#[cfg(not(target_os = "macos"))]
fn move_to_system_trash(_path: &Path) -> io::Result<PathBuf> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "there is no system Trash on this platform",
    ))
}

fn move_into_folder(folder: &Path, path: &Path) -> io::Result<PathBuf> {
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the path names no file or folder",
        )
    })?;
    let numbered_file = fs::symlink_metadata(path)?.is_file();
    fs::create_dir_all(folder)?;
    for number in 1..=MAX_FOLDER_NAMES {
        let destination = folder.join(numbered_name(name, number, numbered_file));
        match fs::symlink_metadata(&destination) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return fs::rename(path, &destination).map(|()| destination);
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "every name for the item is taken in the Trash folder",
    ))
}

fn numbered_name(name: &std::ffi::OsStr, number: u32, file: bool) -> OsString {
    if number == 1 {
        return name.to_owned();
    }
    let path = Path::new(name);
    let (stem, extension) = match (file, path.file_stem(), path.extension()) {
        (true, Some(stem), Some(extension)) => (stem, Some(extension)),
        _ => (name, None),
    };
    let mut numbered = stem.to_owned();
    numbered.push(format!(" {number}"));
    if let Some(extension) = extension {
        numbered.push(".");
        numbered.push(extension);
    }
    numbered
}

#[cfg(test)]
mod tests {
    use super::Trash;
    use std::error::Error;
    use std::fs;

    #[test]
    fn a_trash_folder_numbers_a_taken_name() -> Result<(), Box<dyn Error>> {
        let home = tempfile::tempdir()?;
        let trash = Trash::Folder(home.path().join("Trash"));
        for content in ["first", "second"] {
            let folder = home.path().join("sheets");
            fs::create_dir_all(&folder)?;
            fs::write(folder.join("SKILL.md"), content)?;
            trash.move_item(&folder)?;
            let file = home.path().join("notes.md");
            fs::write(&file, content)?;
            trash.move_item(&file)?;
        }
        let read = |name: &str| fs::read_to_string(home.path().join("Trash").join(name));
        assert_eq!(read("sheets/SKILL.md")?, "first");
        assert_eq!(read("sheets 2/SKILL.md")?, "second");
        assert_eq!(read("notes.md")?, "first");
        assert_eq!(read("notes 2.md")?, "second");
        assert!(!home.path().join("sheets").exists());
        Ok(())
    }
}
