//! The opt-in login `LaunchAgent`. The shared preference file itself lives in
//! `runtime::preferences`.

use runtime::preferences::{reject_symlink, reject_symlink_ancestors};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use std::os::unix::fs::PermissionsExt;

const LAUNCH_AGENT_LABEL: &str = "ai.kitling.desktop";
const LAUNCH_AGENT_FILE_NAME: &str = "ai.kitling.desktop.plist";
const LAUNCH_AGENT_EXECUTABLE_NAME: &str = "Kitling";
/// Marks a launch the `LaunchAgent` started at login, which stays in the menu bar.
pub(crate) const LAUNCHED_AT_LOGIN_ARG: &str = "--launched-at-login";

/// The `LaunchAgent` is the only lifecycle artifact `Kitling` owns outside its
/// application-support directory. It is deliberately not a `KeepAlive` service, so quitting
/// `Kitling` stays a real quit while the opt-in plist is retained for the next user login.
fn launch_agent_path_for_home(home: &Path) -> PathBuf {
    home.join("Library")
        .join("LaunchAgents")
        .join(LAUNCH_AGENT_FILE_NAME)
}

fn launch_agent_contents(executable: &Path) -> io::Result<String> {
    validate_launch_executable(executable)?;
    let executable = executable.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the Kitling executable path is not valid UTF-8",
        )
    })?;
    let executable = xml_escape(executable);
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key>\n  <string>{LAUNCH_AGENT_LABEL}</string>\n  <key>LimitLoadToSessionType</key>\n  <string>Aqua</string>\n  <key>ProgramArguments</key>\n  <array>\n    <string>{executable}</string>\n    <string>{LAUNCHED_AT_LOGIN_ARG}</string>\n  </array>\n  <key>RunAtLoad</key>\n  <true/>\n  <key>KeepAlive</key>\n  <false/>\n</dict>\n</plist>\n"
    ))
}

/// Reconciles the user-owned `LaunchAgent` without invoking launchctl or any external harness.
///
/// Enabling atomically replaces only `Kitling`'s own regular plist. Disabling removes that plist,
/// but refuses to follow or delete symlinks. A missing plist is already-clean state.
fn reconcile_launch_agent(enabled: bool, home: &Path, executable: &Path) -> io::Result<()> {
    let path = launch_agent_path_for_home(home);
    if !enabled {
        return remove_launch_agent(&path);
    }
    let contents = launch_agent_contents(executable)?;
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the LaunchAgent path has no parent folder",
        )
    })?;
    reject_symlink_ancestors(parent, home)?;
    fs::create_dir_all(parent)?;
    reject_symlink(&path)?;
    if let Ok(metadata) = fs::symlink_metadata(&path)
        && !metadata.file_type().is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "refusing to replace a non-file at Kitling's LaunchAgent path",
        ));
    }
    if let Ok(existing) = fs::read_to_string(&path)
        && existing == contents
    {
        return Ok(());
    }

    let temporary = path.with_extension("plist.tmp");
    reject_symlink(&temporary)?;
    if temporary.exists() {
        fs::remove_file(&temporary)?;
    }
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, &path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub(crate) fn reconcile_launch_at_login(enabled: bool) -> Result<(), String> {
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "Kitling couldn't find the current user's home folder.".to_owned())?;
    let executable = env::current_exe()
        .map_err(|error| format!("Kitling couldn't locate its executable: {error}"))?;
    reconcile_launch_agent(enabled, &home, &executable).map_err(|error| {
        format!(
            "Kitling couldn't {} its launch-at-login setting: {error}",
            if enabled { "enable" } else { "disable" }
        )
    })
}

fn remove_launch_agent(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to remove a symlink at Kitling's LaunchAgent path",
        )),
        Ok(metadata) if !metadata.file_type().is_file() => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "refusing to remove a non-file at Kitling's LaunchAgent path",
        )),
        Ok(_) => fs::remove_file(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let temporary = path.with_extension("plist.tmp");
            if fs::symlink_metadata(&temporary).is_ok() {
                reject_symlink(&temporary)?;
                fs::remove_file(&temporary)?;
            }
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn validate_launch_executable(executable: &Path) -> io::Result<()> {
    if !executable.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the Kitling executable path must be absolute",
        ));
    }
    if executable.file_name().and_then(|name| name.to_str()) != Some(LAUNCH_AGENT_EXECUTABLE_NAME) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the LaunchAgent may only start the Kitling executable",
        ));
    }
    let is_app_bundle = executable
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        == Some("MacOS")
        && executable
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            == Some("Contents")
        && executable
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .is_some_and(|name| name.to_string_lossy().ends_with(".app"));
    if !is_app_bundle {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the LaunchAgent may only start Kitling from an application bundle",
        ));
    }
    Ok(())
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn launch_agent_is_opt_in_idempotent_and_removed_cleanly() -> io::Result<()> {
        let temporary = tempdir()?;
        let executable = Path::new("/Applications/Kitling.app/Contents/MacOS/Kitling");
        let path = launch_agent_path_for_home(temporary.path());

        reconcile_launch_agent(false, temporary.path(), executable)?;
        assert!(!path.exists());
        reconcile_launch_agent(true, temporary.path(), executable)?;
        let contents = fs::read_to_string(&path)?;
        assert!(contents.contains("<true/>"));
        assert!(contents.contains("<false/>"));
        assert!(contents.contains("/Applications/Kitling.app/Contents/MacOS/Kitling"));
        assert!(
            contents.contains("<string>--launched-at-login</string>"),
            "a login launch must be told apart from the person opening the app"
        );
        assert!(!contents.contains("KeepAlive>true"));
        reconcile_launch_agent(true, temporary.path(), executable)?;
        assert_eq!(fs::read_to_string(&path)?, contents);
        reconcile_launch_agent(false, temporary.path(), executable)?;
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn launch_agent_rejects_non_kitling_executables() {
        let result = launch_agent_contents(Path::new("/usr/local/bin/harness-plugin"));
        assert_eq!(
            result.err().map(|error| error.kind()),
            Some(io::ErrorKind::InvalidInput)
        );
    }

    #[test]
    fn launch_agent_cleanup_never_follows_a_symlink() -> io::Result<()> {
        use std::os::unix::fs::symlink;

        let temporary = tempdir()?;
        let target = temporary.path().join("owned-by-someone-else.plist");
        fs::write(&target, "do not remove")?;
        let path = launch_agent_path_for_home(temporary.path());
        let parent = path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "LaunchAgent path has no parent",
            )
        })?;
        fs::create_dir_all(parent)?;
        symlink(&target, &path)?;

        let result = reconcile_launch_agent(
            false,
            temporary.path(),
            Path::new("/Applications/Kitling.app/Contents/MacOS/Kitling"),
        );
        assert_eq!(
            result.err().map(|error| error.kind()),
            Some(io::ErrorKind::PermissionDenied)
        );
        assert_eq!(fs::read_to_string(target)?, "do not remove");
        Ok(())
    }
}
