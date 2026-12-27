//! Where a harness's command is installed. Only stats files; never runs one.

use std::cmp::Ordering;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Folders under `home` where harness installers, package managers and version managers place
/// user executables: installers' own folders, version-manager shims, pnpm's global folder (its
/// macOS, then Linux default), the `n` folder `n-install` creates, and fnm's default Node
/// version (its Linux/XDG, then macOS default).
const USER_BIN_FOLDERS: [&str; 15] = [
    ".local/bin",
    ".claude/local",
    ".amp/bin",
    ".bun/bin",
    ".opencode/bin",
    ".volta/bin",
    ".local/share/mise/shims",
    ".asdf/shims",
    ".npm-global/bin",
    ".cargo/bin",
    "Library/pnpm",
    ".local/share/pnpm",
    "n/bin",
    ".local/share/fnm/aliases/default/bin",
    "Library/Application Support/fnm/aliases/default/bin",
];

/// Folders under `home` where a Node version manager keeps one folder per installed version,
/// and each version's executables folder within it: nvm, then fnm's Linux/XDG and macOS
/// defaults.
const NODE_VERSION_FOLDERS: [(&str, &str); 3] = [
    (".nvm/versions/node", "bin"),
    (".local/share/fnm/node-versions", "installation/bin"),
    (
        "Library/Application Support/fnm/node-versions",
        "installation/bin",
    ),
];

/// Folders where harness installers and version managers place user executables under `home`,
/// each installed Node version's newest first.
pub(crate) fn user_bin_folders(home: &Path) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = USER_BIN_FOLDERS
        .into_iter()
        .map(|relative| home.join(relative))
        .collect();
    for (versions, bin) in NODE_VERSION_FOLDERS {
        folders.extend(node_version_bin_folders(&home.join(versions), bin));
    }
    folders
}

/// The folders under `home` that gain an entry when a version manager installs a Node version.
pub(crate) fn node_version_folders(home: &Path) -> Vec<PathBuf> {
    NODE_VERSION_FOLDERS
        .into_iter()
        .map(|(versions, _)| home.join(versions))
        .collect()
}

/// `bin` inside each version folder below `versions`, highest version first. Lists the folder;
/// reads nothing inside it.
fn node_version_bin_folders(versions: &Path, bin: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(versions) else {
        return Vec::new();
    };
    let mut names: Vec<OsString> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .filter(|name| !name.as_encoded_bytes().starts_with(b"."))
        .collect();
    names.sort_by(|left, right| newest_version_first(left, right));
    names
        .into_iter()
        .map(|name| versions.join(name).join(bin))
        .collect()
}

/// Orders version folder names (`v22.1.0`) by their numeric parts, highest first; names that
/// compare equal fall back to byte order so the order is always the same.
fn newest_version_first(left: &OsStr, right: &OsStr) -> Ordering {
    let parts = |name: &OsStr| {
        name.to_string_lossy()
            .trim_start_matches('v')
            .split(['.', '-'])
            .map(|part| part.parse::<u64>().ok())
            .collect::<Vec<_>>()
    };
    parts(right).cmp(&parts(left)).then_with(|| left.cmp(right))
}

pub(crate) fn candidate_paths(
    name: &str,
    path: Option<&OsStr>,
    home: Option<&Path>,
    include_system: bool,
) -> Vec<PathBuf> {
    candidate_folders(path, home, include_system)
        .into_iter()
        .map(|folder| folder.join(name))
        .collect()
}

fn candidate_folders(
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
}

/// The `PATH` to run `command` with: its own folder, then every folder [`find_command`]
/// searches.
///
/// A script's `#!/usr/bin/env node` then finds a Node that a version manager installed, which
/// the short `PATH` of an app started from the Dock lacks.
#[must_use]
pub fn child_path(command: &Path, path: Option<&OsStr>, home: Option<&Path>) -> OsString {
    let folders = command
        .parent()
        .map(Path::to_path_buf)
        .into_iter()
        .chain(candidate_folders(path, home, true))
        // One folder with a separator in its name would make the whole list unusable.
        .filter(|folder| std::env::join_paths([folder]).is_ok());
    std::env::join_paths(folders).unwrap_or_default()
}

/// A harness command `name`, found where harnesses install.
///
/// `PATH` comes first (absolute entries only: a relative one would resolve against whatever
/// folder the app runs in), then the folders installers, package managers and version managers
/// use under `home` (`~/.local/bin`, `~/.claude/local`, `~/.amp/bin`, `~/.bun/bin`,
/// `~/.opencode/bin`, shims, pnpm, `n`, and each Node version nvm or fnm installed, the highest
/// first), then Homebrew's: an app started from the Dock has a short `PATH`.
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

pub(crate) fn is_executable(path: &Path) -> bool {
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
    fn a_child_finds_the_node_a_version_manager_installed() -> std::io::Result<()> {
        let home = tempfile::tempdir()?;
        let node = home.path().join(".nvm/versions/node/v22.1.0/bin");
        executable(&node, "node")?;
        let command = home.path().join(".npm-global/bin/claude");
        let path = child_path(
            &command,
            Some(OsStr::new("/usr/bin:/bin")),
            Some(home.path()),
        );
        let folders: Vec<PathBuf> = std::env::split_paths(&path).collect();
        assert_eq!(
            folders[..3],
            [
                home.path().join(".npm-global/bin"),
                PathBuf::from("/usr/bin"),
                PathBuf::from("/bin"),
            ]
        );
        assert!(folders.contains(&node));
        Ok(())
    }

    #[test]
    fn a_relative_path_entry_is_skipped() -> std::io::Result<()> {
        let folder = tempfile::tempdir()?;
        let bin = folder.path().join("bin");
        executable(&bin, "kitling-test-tool")?;
        let depth = std::env::current_dir()?.components().count() - 1;
        let same_folder_spelled_relative =
            Path::new(&"../".repeat(depth)).join(bin.strip_prefix("/").unwrap_or(&bin));
        assert!(
            same_folder_spelled_relative
                .join("kitling-test-tool")
                .is_file(),
            "it would resolve: {same_folder_spelled_relative:?}"
        );
        assert_eq!(
            find_command(
                "kitling-test-tool",
                Some(same_folder_spelled_relative.as_os_str()),
                None
            ),
            None
        );
        assert!(find_command("kitling-test-tool", Some(bin.as_os_str()), None).is_some());
        Ok(())
    }

    #[test]
    fn the_highest_installed_node_version_is_searched_first() -> std::io::Result<()> {
        let home = tempfile::tempdir()?;
        let versions = home.path().join(".nvm/versions/node");
        executable(&versions.join("v9.11.2/bin"), "kitling-test-tool")?;
        let newest = executable(&versions.join("v22.1.0/bin"), "kitling-test-tool")?;
        executable(&versions.join("v22.0.9/bin"), "kitling-test-tool")?;
        assert_eq!(
            find_command("kitling-test-tool", None, Some(home.path())),
            Some(newest)
        );
        Ok(())
    }
}
