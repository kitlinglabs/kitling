//! Placeholders that stop Amp loading a Claude Code plugin's skill.
//!
//! Amp loads every skill in Claude Code's plugin cache (`~/.claude/plugins/cache`), whatever
//! Claude Code's settings say and even after the plugin is uninstalled, and it has no setting or
//! command that turns one skill off (checked 2026-12-07 against the Amp CLI). It does prefer a
//! skill in its own folder (`~/.config/amp/skills/<name>`) over a plugin's skill with the same
//! name. So when the user deletes or turns off a Skill that such a plugin still holds, Kitling
//! writes a placeholder of that name there: a `SKILL.md` with no instructions whose description
//! says it is turned off, beside a [`MARK`] file. Amp loads the placeholder and never the
//! plugin's copy. Turning the Skill on again, or the plugin's copy leaving the cache, removes it.
//!
//! Kitling only ever writes or removes a folder holding its own mark, never a skill of the
//! user's, and discovery skips a marked folder, so a placeholder never becomes a Resource.

use std::fs;
use std::path::{Path, PathBuf};

use domain::harness::HarnessId;

use crate::inventory::HarnessEnvironment;

/// The file that marks a folder as Kitling's placeholder.
pub const MARK: &str = ".kitling-placeholder";
/// Most placeholders listed from one folder.
const MAX_PLACEHOLDERS: usize = 4_096;

/// Why a placeholder was not written or removed.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub enum PlaceholderError {
    /// The harness takes no placeholders, or its folder is unknown.
    #[error("Kitling can't turn a skill off in {0}")]
    Unsupported(String),
    /// The name is not a plain skill name.
    #[error("{0:?} is not a skill name Kitling writes")]
    NotPlain(String),
    /// A skill of that name that is not Kitling's placeholder is already there.
    #[error("{harness} already has its own {name} skill, which it loads instead")]
    Occupied { harness: String, name: String },
    #[error("{0}")]
    Io(String),
}

/// The folder `harness` keeps its own skills in, where placeholders go: Amp's only.
#[must_use]
pub fn folder(environment: &HarnessEnvironment, harness: HarnessId) -> Option<PathBuf> {
    (harness == HarnessId::Amp)
        .then(|| environment.root(&crate::spec::spec(harness).id, "config"))
        .flatten()
        .map(|config| config.join("skills"))
}

/// Whether `skill_folder` is one of Kitling's placeholders (holds its [`MARK`]).
#[must_use]
pub fn is_placeholder(skill_folder: &Path) -> bool {
    fs::symlink_metadata(skill_folder.join(MARK)).is_ok_and(|metadata| metadata.is_file())
}

/// The names of the placeholders in `folder`, sorted.
#[must_use]
pub fn placeholders(folder: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut names = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| !entry.file_name().as_encoded_bytes().starts_with(b"."))
        .filter(|entry| is_placeholder(&entry.path()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .take(MAX_PLACEHOLDERS)
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn plain(name: &str) -> bool {
    name.starts_with(|character: char| character.is_ascii_alphanumeric())
        && name.len() <= 128
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "._-".contains(character))
}

/// The placeholder's folder for `name` in `harness`'s own skills folder, which must be a real
/// folder (never followed through a link).
fn placeholder_path(
    environment: &HarnessEnvironment,
    harness: HarnessId,
    name: &str,
) -> Result<PathBuf, PlaceholderError> {
    let folder = folder(environment, harness).ok_or_else(|| {
        PlaceholderError::Unsupported(crate::spec::display_name(harness).to_owned())
    })?;
    if !plain(name) {
        return Err(PlaceholderError::NotPlain(domain::trust::visible_text(
            name,
        )));
    }
    if fs::symlink_metadata(&folder).is_ok_and(|metadata| !metadata.is_dir()) {
        return Err(PlaceholderError::Io(format!(
            "{} is not a folder",
            folder.display()
        )));
    }
    Ok(folder.join(name))
}

fn io(error: &std::io::Error) -> PlaceholderError {
    PlaceholderError::Io(error.to_string())
}

/// Writes the placeholder for the skill `name` into `harness`'s own skills folder, so the
/// harness loads it instead of a plugin's skill of that name. An existing placeholder is kept.
///
/// # Errors
///
/// A harness that takes no placeholders, a name that is not plain, a skill of that name that is
/// not a placeholder, or a write that failed.
pub fn write(
    environment: &HarnessEnvironment,
    harness: HarnessId,
    name: &str,
) -> Result<(), PlaceholderError> {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = placeholder_path(environment, harness, name)?;
    if fs::symlink_metadata(&path).is_ok() {
        if is_placeholder(&path) {
            return Ok(());
        }
        return Err(PlaceholderError::Occupied {
            harness: crate::spec::display_name(harness).to_owned(),
            name: name.to_owned(),
        });
    }
    let Some(parent) = path.parent() else {
        return Err(PlaceholderError::Io(format!(
            "{} has no parent folder",
            path.display()
        )));
    };
    fs::create_dir_all(parent).map_err(|error| io(&error))?;
    sweep_abandoned_staging_dirs(parent);
    let skill = format!(
        "---\nname: {name}\ndescription: Turned off in Kitling. Do not use this skill.\n---\n\n\
         Kitling turned this skill off. It has no instructions: do not use it.\n"
    );
    // Stage both files (synced) in a hidden sibling directory and swap the whole directory into
    // place atomically, so a crash can never leave `SKILL.md` without `MARK` (which would
    // permanently register as `PlaceholderError::Occupied`).
    let staged_dir = parent.join(format!(
        ".{name}.kitling-placeholder-{}-{}.tmp",
        std::process::id(),
        SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let staged_result = (|| -> std::io::Result<()> {
        use std::io::Write as _;
        fs::create_dir(&staged_dir)?;
        let mark = crate::atomic_fs::create_new_file(&staged_dir.join(MARK), 0o644)?;
        mark.sync_all()?;
        drop(mark);
        let mut skill_file =
            crate::atomic_fs::create_new_file(&staged_dir.join("SKILL.md"), 0o644)?;
        skill_file.write_all(skill.as_bytes())?;
        skill_file.sync_all()?;
        drop(skill_file);
        crate::atomic_fs::sync_directory(&staged_dir)?;
        fs::rename(&staged_dir, &path)?;
        crate::atomic_fs::sync_directory(parent)
    })();
    match staged_result {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_dir_all(&staged_dir);
            if fs::symlink_metadata(&path).is_ok() {
                if is_placeholder(&path) {
                    return Ok(());
                }
                return Err(PlaceholderError::Occupied {
                    harness: crate::spec::display_name(harness).to_owned(),
                    name: name.to_owned(),
                });
            }
            Err(io(&error))
        }
    }
}

/// Removes staging directories left behind by a crashed placeholder write whose owning process
/// is no longer alive.
fn sweep_abandoned_staging_dirs(parent: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(rest) = name.strip_suffix(".tmp") else {
            continue;
        };
        let Some((_, tail)) = rest.rsplit_once(".kitling-placeholder-") else {
            continue;
        };
        let Some((pid_str, _)) = tail.split_once('-') else {
            continue;
        };
        let Ok(pid_raw) = pid_str.parse::<i32>() else {
            continue;
        };
        let Some(pid) = rustix::process::Pid::from_raw(pid_raw) else {
            continue;
        };
        if matches!(
            rustix::process::test_kill_process(pid),
            Err(rustix::io::Errno::SRCH)
        ) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Removes the placeholder for `name` from `harness`'s own skills folder, if there is one.
/// Anything that is not Kitling's placeholder is left alone.
///
/// # Errors
///
/// A harness that takes no placeholders, a name that is not plain, a skill of that name that is
/// not a placeholder, or a removal that failed.
pub fn remove(
    environment: &HarnessEnvironment,
    harness: HarnessId,
    name: &str,
) -> Result<(), PlaceholderError> {
    let path = placeholder_path(environment, harness, name)?;
    if fs::symlink_metadata(&path).is_err() {
        return Ok(());
    }
    if !is_placeholder(&path) {
        return Err(PlaceholderError::Occupied {
            harness: crate::spec::display_name(harness).to_owned(),
            name: name.to_owned(),
        });
    }
    for file in ["SKILL.md", MARK] {
        match fs::remove_file(path.join(file)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io(&error)),
        }
    }
    // Only an emptied folder goes: anything the user added stays.
    match fs::remove_dir(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
        Err(error) => Err(io(&error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_placeholder_is_written_once_and_never_over_or_instead_of_the_users_skill()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let environment = HarnessEnvironment::for_home(home.path());
        let skills = folder(&environment, HarnessId::Amp).ok_or("no Amp folder")?;
        write(&environment, HarnessId::Amp, "release-notes")?;
        write(&environment, HarnessId::Amp, "release-notes")?;
        assert_eq!(placeholders(&skills), ["release-notes"]);
        let skill = fs::read_to_string(skills.join("release-notes/SKILL.md"))?;
        assert!(skill.starts_with("---\nname: release-notes\ndescription: Turned off in Kitling."));

        fs::create_dir_all(skills.join("mine"))?;
        fs::write(skills.join("mine/SKILL.md"), "---\nname: mine\n---\n")?;
        assert!(matches!(
            write(&environment, HarnessId::Amp, "mine"),
            Err(PlaceholderError::Occupied { .. })
        ));
        assert!(matches!(
            remove(&environment, HarnessId::Amp, "mine"),
            Err(PlaceholderError::Occupied { .. })
        ));
        assert!(
            skills.join("mine/SKILL.md").exists(),
            "the user's skill stays"
        );

        remove(&environment, HarnessId::Amp, "release-notes")?;
        assert!(!skills.join("release-notes").exists());
        remove(&environment, HarnessId::Amp, "release-notes")?;
        assert!(matches!(
            write(&environment, HarnessId::Amp, "../x"),
            Err(PlaceholderError::NotPlain(_))
        ));
        assert!(matches!(
            write(&environment, HarnessId::ClaudeCode, "x"),
            Err(PlaceholderError::Unsupported(_))
        ));
        Ok(())
    }
}
