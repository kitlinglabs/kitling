//! Setting aside a Library that can't be opened, so an empty one can start in its folder.
//!
//! Nothing is deleted: the folder is renamed beside itself, and the person can open it again
//! with `--data-dir` or hand it to support.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// How many numbered names are tried before giving up on a free one.
const MAX_ASIDE_SUFFIX: u32 = 99;

/// Where [`set_aside`] would move the Library at `root` on `date` (`YYYY-MM-DD`).
///
/// The new name is beside it, `<folder> (couldn't open <date>)`, numbered from 2 when that
/// name is taken. `None` when `root` has no parent or name, or every numbered name is taken.
#[must_use]
pub fn aside_path(root: &Path, date: &str) -> Option<PathBuf> {
    let parent = root.parent()?;
    let name = root.file_name()?.to_string_lossy();
    let base = format!("{name} (couldn't open {date})");
    std::iter::once(base.clone())
        .chain((2..=MAX_ASIDE_SUFFIX).map(|number| format!("{base} {number}")))
        .map(|candidate| parent.join(candidate))
        .find(|candidate| !candidate.exists())
}

/// Renames the Library at `root` to [`aside_path`] and returns where it went. Blocking.
///
/// # Errors
///
/// Returns the rename's error, or [`io::ErrorKind::AlreadyExists`] when no free name is left.
pub fn set_aside(root: &Path, date: &str) -> io::Result<PathBuf> {
    let aside = aside_path(root, date).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("no free name beside {}", root.display()),
        )
    })?;
    fs::rename(root, &aside)?;
    Ok(aside)
}

#[cfg(test)]
mod tests {
    use super::{aside_path, set_aside};
    use std::{fs, io};

    #[test]
    fn a_library_is_moved_beside_itself_and_keeps_its_files() -> io::Result<()> {
        let parent = tempfile::tempdir()?;
        let root = parent.path().join("Library");
        fs::create_dir_all(&root)?;
        fs::write(root.join("workspace.db"), "damaged")?;

        let aside = set_aside(&root, "2026-11-29")?;

        assert_eq!(
            aside,
            parent.path().join("Library (couldn't open 2026-11-29)")
        );
        assert!(!root.exists(), "the folder is free for a new Library");
        assert_eq!(fs::read_to_string(aside.join("workspace.db"))?, "damaged");
        Ok(())
    }

    #[test]
    fn a_taken_name_is_numbered() -> io::Result<()> {
        let parent = tempfile::tempdir()?;
        let root = parent.path().join("Library");
        fs::create_dir_all(&root)?;
        fs::create_dir_all(parent.path().join("Library (couldn't open 2026-11-29)"))?;

        assert_eq!(
            aside_path(&root, "2026-11-29"),
            Some(parent.path().join("Library (couldn't open 2026-11-29) 2"))
        );
        Ok(())
    }
}
