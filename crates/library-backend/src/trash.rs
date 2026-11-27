//! Where deleting a copy that changed in a harness puts it: the Trash, so a wrong click can
//! still be undone. Kitling never removes such a copy outright.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use harnesses::inventory::HarnessEnvironment;

/// Most numbered names tried for one item in a [`Trash::Folder`] before giving up.
const MAX_FOLDER_NAMES: u32 = 10_000;

/// The Trash a backend moves changed copies to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Trash {
    /// The person's own Trash (`NSFileManager` on macOS, so no Finder automation prompt). There
    /// is none on other platforms, so a move there fails and the copy stays.
    System,
    /// A folder standing in for the Trash: tests, and a hermetic harness home such as the verify
    /// sandbox's. Items keep their name, numbered when one is taken (`sheets`, `sheets 2`).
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

    /// Whether a move can succeed here at all; checked before a deletion touches anything.
    pub(crate) const fn is_available(&self) -> bool {
        match self {
            Self::System => cfg!(target_os = "macos"),
            Self::Folder(_) => true,
        }
    }

    /// Moves the file or folder at `path` into the Trash. On failure it stays where it was.
    pub(crate) fn move_item(&self, path: &Path) -> io::Result<()> {
        match self {
            Self::System => move_to_system_trash(path),
            Self::Folder(folder) => move_into_folder(folder, path),
        }
    }
}

#[cfg(target_os = "macos")]
fn move_to_system_trash(path: &Path) -> io::Result<()> {
    use objc2_foundation::{NSFileManager, NSURL};
    let url = NSURL::from_file_path(path).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the path cannot be named as a file URL",
        )
    })?;
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|error| io::Error::other(error.localizedDescription().to_string()))
}

#[cfg(not(target_os = "macos"))]
fn move_to_system_trash(_path: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "there is no system Trash on this platform",
    ))
}

/// Moves `path` into `folder` under its own name, or the first numbered one that is free.
fn move_into_folder(folder: &Path, path: &Path) -> io::Result<()> {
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
                return fs::rename(path, destination);
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "every name for the item is taken in the Trash folder",
    ))
}

/// `name` as the `number`th item of that name: itself first, then `name 2`; a file keeps its
/// extension last (`notes 2.md`).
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

    /// A Trash folder never overwrites what it already holds: a second item of one name is
    /// numbered, a file before its extension.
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
