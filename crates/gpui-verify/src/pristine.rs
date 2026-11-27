//! Pristine starting state for every frame: what one frame changes (a record created or
//! deleted, a preference saved under `HOME`) never reaches the next.
//!
//! The data folder under `--data-dir` is only a template: each frame opens its own copy.
//! `HOME` is snapshotted once, before the first frame, and put back before each one.

use std::io;
use std::path::{Path, PathBuf};

/// The folder, inside the sandbox, holding each frame's data copy and the `HOME` snapshot.
const FRAMES_DIRECTORY: &str = "frames";
/// The `HOME` snapshot's folder inside [`FRAMES_DIRECTORY`].
const HOME_SNAPSHOT: &str = "home-snapshot";

/// Copies `from` into `to` (created if missing), recursively. Symbolic links are copied as
/// links, never followed, so a copy never reads outside `from`.
///
/// # Errors
///
/// Fails when a file or folder cannot be read or written.
pub fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_symlink() {
            copy_link(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn copy_link(link: &Path, target: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(std::fs::read_link(link)?, target)
}

/// Symbolic links are not copied on platforms without Unix links: the copy would have to
/// follow them, and a copy never reads outside its source.
#[cfg(not(unix))]
fn copy_link(link: &Path, _target: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!("cannot copy the symbolic link {}", link.display()),
    ))
}

/// Empties `dir` (keeping the folder itself), then copies `from` into it.
///
/// # Errors
///
/// Fails when an entry cannot be removed, read, or written.
pub fn replace_contents(dir: &Path, from: &Path) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        } else {
            std::fs::remove_file(entry.path())?;
        }
    }
    copy_tree(from, dir)
}

/// The sandbox's pristine state: the data template and the `HOME` snapshot.
#[derive(Debug)]
pub struct Pristine {
    library: PathBuf,
    home: PathBuf,
    frames: PathBuf,
}

impl Pristine {
    /// Snapshots `home` under `root` (the sandbox) before any frame runs. `library` is the
    /// data template, never opened itself.
    ///
    /// # Errors
    ///
    /// Fails when the snapshot cannot be written.
    pub fn capture(root: &Path, home: &Path, library: &Path) -> io::Result<Self> {
        let frames = root.join(FRAMES_DIRECTORY);
        if frames.exists() {
            std::fs::remove_dir_all(&frames)?;
        }
        copy_tree(home, &frames.join(HOME_SNAPSHOT))?;
        Ok(Self {
            library: library.to_path_buf(),
            home: home.to_path_buf(),
            frames,
        })
    }

    /// Prepares the frame named `name` (one path component, unique within the run): puts `HOME` back as it was before the first frame, and returns a
    /// fresh copy of the data template for this frame alone. Call [`Self::finish`] once the
    /// frame's window is closed.
    ///
    /// # Errors
    ///
    /// Fails when `HOME` cannot be restored or the data cannot be copied.
    pub fn begin(&self, name: &str) -> io::Result<PathBuf> {
        replace_contents(&self.home, &self.frames.join(HOME_SNAPSHOT))?;
        let library = self.frames.join(name).join("library");
        copy_tree(&self.library, &library)?;
        Ok(library)
    }

    /// Removes the data copy of the frame named `name`, so a long run never fills the disk.
    ///
    /// # Errors
    ///
    /// Fails when the copy cannot be removed.
    pub fn finish(&self, name: &str) -> io::Result<()> {
        let frame = self.frames.join(name);
        if frame.exists() {
            std::fs::remove_dir_all(frame)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|error| panic!("{error}"));
        }
        std::fs::write(path, text).unwrap_or_else(|error| panic!("{error}"));
    }

    fn read(path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    /// What a frame writes into its data copy or `HOME` is gone when the next frame begins: the
    /// next frame gets an untouched data copy and `HOME` as it was before the first frame.
    #[test]
    fn each_frame_starts_from_the_pristine_library_and_home() {
        let root = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let home = root.path().join("home");
        let template = root.path().join("library");
        write(&home.join("prefs/theme"), "light");
        write(&template.join("resources/code-review/SKILL.md"), "v1");
        let pristine = Pristine::capture(root.path(), &home, &template)
            .unwrap_or_else(|error| panic!("{error}"));

        let first = pristine
            .begin("first")
            .unwrap_or_else(|error| panic!("{error}"));
        assert_ne!(first, template, "a frame never opens the template itself");
        write(&first.join("resources/code-review/SKILL.md"), "edited");
        write(&first.join("resources/leak-probe/SKILL.md"), "new");
        write(&home.join("prefs/theme"), "dark");
        write(&home.join("added"), "x");
        pristine
            .finish("first")
            .unwrap_or_else(|error| panic!("{error}"));

        let second = pristine
            .begin("second")
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            read(&second.join("resources/code-review/SKILL.md")).as_deref(),
            Some("v1")
        );
        assert!(!second.join("resources/leak-probe").exists());
        assert_eq!(read(&home.join("prefs/theme")).as_deref(), Some("light"));
        assert!(!home.join("added").exists());
        assert_eq!(
            read(&template.join("resources/code-review/SKILL.md")).as_deref(),
            Some("v1"),
            "the template is never changed"
        );
        assert!(!first.exists(), "a finished frame's copy is removed");
    }

    /// A frame's data copy is named by the frame, not by how many frames ran before it, so a
    /// screen that shows the Library's location looks the same however the run is selected.
    #[test]
    fn a_frame_copy_is_named_by_its_frame() {
        let root = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let home = root.path().join("home");
        let template = root.path().join("library");
        write(&home.join("prefs/theme"), "light");
        write(&template.join("resources/code-review/SKILL.md"), "v1");
        let pristine = Pristine::capture(root.path(), &home, &template)
            .unwrap_or_else(|error| panic!("{error}"));
        let library = pristine
            .begin("settings-general.light.regular")
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            library,
            root.path()
                .join("frames/settings-general.light.regular/library")
        );
        pristine
            .finish("settings-general.light.regular")
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(!library.exists(), "finishing removes the frame's copy");
    }
}
