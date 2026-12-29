//! Exact copies of one file, folder or link: content, modes and links, durably written. What
//! undoing Setup gives back is one of these.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::durability::{barrier_sync_directory, sync_directory, sync_file};

/// Copies the item at `from` to `to`, replacing what a stopped copy left there. `to` appears
/// whole or not at all.
pub fn save(from: &Path, to: &Path) -> io::Result<()> {
    let folder = parent(to)?;
    fs::create_dir_all(folder)?;
    let partial = beside(to, "partial")?;
    remove(&partial)?;
    copy(from, &partial, true)?;
    remove(to)?;
    fs::rename(&partial, to)?;
    barrier_sync_directory(folder)
}

/// Puts an exact copy of `saved` at `path`, in place of what is there. Stopped at any point, a
/// second call finishes: the copy is made beside `path` first, then takes its place.
///
/// Writing the copy takes time, so `unchanged` looks at the item at `path` again after it: when
/// it changed, it stays, and the answer is `false`.
pub fn put_back(saved: &Path, path: &Path, unchanged: impl FnOnce() -> bool) -> io::Result<bool> {
    let folder = parent(path)?;
    fs::create_dir_all(folder)?;
    let fresh = beside(path, "kitling-undo")?;
    let aside = beside(path, "kitling-undone")?;
    remove(&fresh)?;
    copy(saved, &fresh, true)?;
    match fs::symlink_metadata(path) {
        Ok(current) => {
            if !unchanged() {
                remove(&fresh)?;
                return Ok(false);
            }
            let both_files = !current.is_dir() && !fs::symlink_metadata(&fresh)?.is_dir();
            if !both_files {
                remove(&aside)?;
                fs::rename(path, &aside)?;
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    fs::rename(&fresh, path)?;
    remove(&aside)?;
    sync_directory(folder)?;
    Ok(true)
}

/// Moves the item at `from` to `to`, where nothing may be yet, on the same volume.
pub fn move_to(from: &Path, to: &Path) -> io::Result<()> {
    let folder = parent(to)?;
    fs::create_dir_all(folder)?;
    if fs::symlink_metadata(to).is_ok() {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
    }
    fs::rename(from, to)?;
    barrier_sync_directory(folder)
}

/// Whether the items at `left` and `right` hold the same content, modes and links.
pub fn same(left: &Path, right: &Path) -> io::Result<bool> {
    let (first, second) = match (fs::symlink_metadata(left), fs::symlink_metadata(right)) {
        (Ok(first), Ok(second)) => (first, second),
        (Err(error), _) | (_, Err(error)) => {
            return if error.kind() == io::ErrorKind::NotFound {
                Ok(false)
            } else {
                Err(error)
            };
        }
    };
    if first.file_type() != second.file_type() {
        return Ok(false);
    }
    if first.is_symlink() {
        return Ok(fs::read_link(left)? == fs::read_link(right)?);
    }
    if first.permissions() != second.permissions() {
        return Ok(false);
    }
    if first.is_file() {
        return Ok(first.len() == second.len() && fs::read(left)? == fs::read(right)?);
    }
    let names = names(left)?;
    if names != self::names(right)? {
        return Ok(false);
    }
    for name in names {
        if !same(&left.join(&name), &right.join(&name))? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Removes the item at `path`, never following a link; nothing there is fine.
pub fn remove(path: &Path) -> io::Result<()> {
    let removed = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) => Err(error),
    };
    match removed {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

/// A copy nothing waits to be on disk for.
pub(crate) fn copy_quickly(from: &Path, to: &Path) -> io::Result<()> {
    copy(from, to, false)
}

fn copy(from: &Path, to: &Path, durable: bool) -> io::Result<()> {
    let metadata = fs::symlink_metadata(from)?;
    if metadata.is_symlink() {
        #[cfg(unix)]
        return std::os::unix::fs::symlink(fs::read_link(from)?, to);
        #[cfg(not(unix))]
        return Err(io::Error::from(io::ErrorKind::Unsupported));
    }
    if metadata.is_file() {
        // Its mode is copied with it, so it is flushed through a read handle.
        fs::copy(from, to)?;
        fs::set_permissions(to, metadata.permissions())?;
        return if durable {
            sync_file(&fs::File::open(to)?)
        } else {
            Ok(())
        };
    }
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is not a file, a folder or a link", from.display()),
        ));
    }
    fs::create_dir(to)?;
    for name in names(from)? {
        copy(&from.join(&name), &to.join(&name), durable)?;
    }
    // Last, so a folder that can't be written to can still be copied.
    fs::set_permissions(to, metadata.permissions())?;
    if durable { sync_directory(to) } else { Ok(()) }
}

fn names(folder: &Path) -> io::Result<Vec<OsString>> {
    let mut names = fs::read_dir(folder)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

fn parent(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
}

fn beside(path: &Path, suffix: &str) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut hidden = OsString::from(".");
    hidden.push(name);
    hidden.push(".");
    hidden.push(suffix);
    Ok(path.with_file_name(hidden))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn skill(folder: &Path) -> io::Result<()> {
        fs::create_dir_all(folder.join("scripts"))?;
        fs::create_dir(folder.join("empty"))?;
        fs::write(folder.join("SKILL.md"), "Mine\n")?;
        fs::set_permissions(folder.join("SKILL.md"), fs::Permissions::from_mode(0o600))?;
        fs::write(folder.join("scripts/run"), "run\n")?;
        fs::set_permissions(
            folder.join("scripts/run"),
            fs::Permissions::from_mode(0o755),
        )?;
        std::os::unix::fs::symlink("SKILL.md", folder.join("alias"))
    }

    #[test]
    fn a_saved_folder_is_put_back_exactly_over_another_one() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let (path, saved) = (root.path().join("deploy"), root.path().join("kept/one"));
        skill(&path)?;
        save(&path, &saved)?;
        assert!(same(&path, &saved)?);

        fs::set_permissions(path.join("SKILL.md"), fs::Permissions::from_mode(0o644))?;
        assert!(!same(&path, &saved)?, "a changed mode is a change");
        fs::write(path.join("added"), "")?;
        assert!(put_back(&saved, &path, || true)?);
        assert!(same(&path, &saved)?);
        assert_eq!(
            names(root.path())?,
            ["deploy", "kept"],
            "nothing is left beside it"
        );
        Ok(())
    }

    /// The copy that takes its place takes time to write: the item is looked at again after it.
    #[test]
    fn an_item_edited_while_its_original_is_copied_stays() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        for (name, is_folder) in [("deploy", true), ("deploy.md", false)] {
            let (path, saved) = (root.path().join(name), root.path().join("kept").join(name));
            let text = if is_folder {
                skill(&path)?;
                path.join("SKILL.md")
            } else {
                fs::write(&path, "original")?;
                path.clone()
            };
            save(&path, &saved)?;
            fs::write(&text, "written by Kitling")?;
            let put_back = put_back(&saved, &path, || {
                assert!(
                    beside(&path, "kitling-undo").is_ok_and(|fresh| fresh.exists()),
                    "the copy is whole by now"
                );
                fs::write(&text, "the person's edit").is_err()
            })?;
            assert!(!put_back, "{name}");
            assert_eq!(fs::read_to_string(&text)?, "the person's edit");
        }
        assert_eq!(
            names(root.path())?,
            ["deploy", "deploy.md", "kept"],
            "nothing is left beside them"
        );
        Ok(())
    }

    #[test]
    fn putting_back_finishes_after_stopping_between_the_two_moves() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let (path, saved) = (root.path().join("deploy"), root.path().join("kept/one"));
        skill(&path)?;
        save(&path, &saved)?;
        fs::rename(&path, beside(&path, "kitling-undone")?)?;
        fs::create_dir(beside(&path, "kitling-undo")?)?;
        assert!(put_back(&saved, &path, || true)?);
        assert!(same(&path, &saved)?);
        assert_eq!(names(root.path())?, ["deploy", "kept"]);
        Ok(())
    }

    #[test]
    fn a_link_that_took_a_folders_place_gives_way_to_it() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let (path, saved) = (root.path().join("deploy"), root.path().join("kept/one"));
        let other = root.path().join("other");
        skill(&path)?;
        save(&path, &saved)?;
        fs::rename(&path, &other)?;
        std::os::unix::fs::symlink(&other, &path)?;
        assert!(put_back(&saved, &path, || true)?);
        assert!(same(&path, &saved)? && !fs::symlink_metadata(&path)?.is_symlink());
        assert!(other.join("SKILL.md").exists(), "what the link named stays");
        Ok(())
    }
}
