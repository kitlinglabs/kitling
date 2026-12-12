//! Where a harness's command is installed. Only stats files; never runs one.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Folders where harness installers and version managers place user executables under `home`.
pub(crate) fn user_bin_folders(home: &Path) -> Vec<PathBuf> {
    [
        ".local/bin",
        ".claude/local",
        ".bun/bin",
        ".opencode/bin",
        ".volta/bin",
        ".local/share/mise/shims",
        ".asdf/shims",
        ".npm-global/bin",
        ".cargo/bin",
    ]
    .into_iter()
    .map(|relative| home.join(relative))
    .collect()
}

pub(crate) fn candidate_paths(
    name: &str,
    path: Option<&OsStr>,
    home: Option<&Path>,
    include_system: bool,
) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = path.map_or_default(|path| {
        std::env::split_paths(path)
            .filter(|folder| folder.is_absolute())
            .collect()
    });
    if let Some(home) = home {
        folders.extend(user_bin_folders(home));
    }
    if include_system {
        folders.push(PathBuf::from("/opt/homebrew/bin"));
        folders.push(PathBuf::from("/usr/local/bin"));
    }
    folders
        .into_iter()
        .map(|folder| folder.join(name))
        .collect()
}

/// A harness command `name`, found where harnesses install.
///
/// `PATH` comes first (absolute entries only: a relative one would resolve against whatever
/// folder the app runs in), then the folders installers use under `home` (`~/.local/bin`,
/// `~/.claude/local`, `~/.bun/bin`, `~/.opencode/bin`, version-manager shims), then Homebrew's:
/// an app started from the Dock has a short `PATH`.
#[must_use]
pub fn find_command(name: &str, path: Option<&OsStr>, home: Option<&Path>) -> Option<PathBuf> {
    candidate_paths(name, path, home, true)
        .into_iter()
        .find(|candidate| is_executable(candidate))
}

/// A harness command `name` installed strictly under `home`, without reading host `PATH` or
/// system directories. Used by hermetic test and verification sandboxes.
#[must_use]
pub(crate) fn find_command_in_home(name: &str, home: &Path) -> Option<PathBuf> {
    candidate_paths(name, None, Some(home), false)
        .into_iter()
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn executable(folder: &Path, name: &str) -> std::io::Result<PathBuf> {
        std::fs::create_dir_all(folder)?;
        let path = folder.join(name);
        std::fs::write(&path, "#!/bin/sh\n")?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        Ok(path)
    }

    #[test]
    fn a_command_is_found_on_path_first_then_in_install_folders() -> std::io::Result<()> {
        let home = tempfile::tempdir()?;
        let installed = executable(&home.path().join(".local/bin"), "kitling-test-tool")?;
        assert_eq!(
            find_command("kitling-test-tool", None, Some(home.path())),
            Some(installed)
        );
        let on_path = tempfile::tempdir()?;
        let first = executable(on_path.path(), "kitling-test-tool")?;
        assert_eq!(
            find_command(
                "kitling-test-tool",
                Some(on_path.path().as_os_str()),
                Some(home.path())
            ),
            Some(first),
            "PATH comes first"
        );
        Ok(())
    }

    #[test]
    fn a_relative_path_entry_is_skipped() -> std::io::Result<()> {
        let folder = tempfile::tempdir()?;
        let bin = folder.path().join("bin");
        executable(&bin, "kitling-test-tool")?;
        // The same folder, spelled relative to the current one: it would resolve, but a
        // relative entry is never tried.
        let depth = std::env::current_dir()?.components().count() - 1;
        let relative = Path::new(&"../".repeat(depth)).join(bin.strip_prefix("/").unwrap_or(&bin));
        assert!(relative.join("kitling-test-tool").is_file(), "{relative:?}");
        assert_eq!(
            find_command("kitling-test-tool", Some(relative.as_os_str()), None),
            None
        );
        assert!(find_command("kitling-test-tool", Some(bin.as_os_str()), None).is_some());
        Ok(())
    }
}
