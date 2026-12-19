//! Clearing the versions of a plugin Claude Code leaves in its cache after uninstalling it.
//!
//! `claude plugin uninstall` takes the plugin out of Claude Code's records but leaves its cached
//! versions in `~/.claude/plugins/cache/<marketplace>/<plugin>/<version>/`, each marked
//! `.orphaned_at`, for Claude Code to delete later (some stay for weeks). Amp loads every skill
//! in that cache, so it keeps loading the uninstalled plugin's skills until then. After an
//! uninstall Kitling ran, Kitling removes those versions itself: only a real folder Claude Code
//! marked `.orphaned_at` and no running process uses. Claude Code records each session using a
//! version as `.in_use/<pid>`; a version with a live one stays, and so does one whose record
//! can't be read.

use std::fs;
use std::path::Path;

/// Most versions of one plugin looked at.
const MAX_VERSIONS: usize = 256;
/// Most `.in_use` entries read per version.
const MAX_IN_USE: usize = 256;

/// Removes the versions of the Claude Code plugin `id` below `cache` that Claude Code left over
/// and nothing uses, and returns how many went.
///
/// `id` is a plain `name@marketplace`. The plugin's folder goes too when that empties it.
/// Nothing is followed through a link.
#[must_use]
pub fn remove_leftover_versions(cache: &Path, id: &str) -> usize {
    let Some((name, marketplace)) = id
        .split_once('@')
        .filter(|_| crate::harness_cli::plain_plugin_id(id))
    else {
        return 0;
    };
    let plugin = cache.join(marketplace).join(name);
    if ![cache, &cache.join(marketplace), &plugin]
        .into_iter()
        .all(real_folder)
    {
        return 0;
    }
    let Ok(entries) = fs::read_dir(&plugin) else {
        return 0;
    };
    let mut removed = 0;
    for version in entries
        .filter_map(Result::ok)
        .take(MAX_VERSIONS)
        .map(|entry| entry.path())
    {
        if !real_folder(&version) || !is_file(&version.join(".orphaned_at")) || in_use(&version) {
            continue;
        }
        match fs::remove_dir_all(&version) {
            Ok(()) => removed += 1,
            Err(error) => tracing::warn!(
                %error,
                path = %version.display(),
                "could not remove a plugin version Claude Code left"
            ),
        }
    }
    // Only an emptied plugin folder goes.
    let _ = fs::remove_dir(&plugin);
    removed
}

fn real_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

fn is_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

/// Whether a running process may use `version`: an `.in_use` entry naming a live process, or
/// one Kitling can't read.
fn in_use(version: &Path) -> bool {
    let folder = version.join(".in_use");
    let Ok(metadata) = fs::symlink_metadata(&folder) else {
        return false;
    };
    if !metadata.is_dir() {
        return true;
    }
    let Ok(entries) = fs::read_dir(&folder) else {
        return true;
    };
    entries.take(MAX_IN_USE).any(|entry| {
        entry
            .ok()
            .and_then(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
            .and_then(rustix::process::Pid::from_raw)
            .is_none_or(|pid| {
                // EPERM: it lives under another user.
                !matches!(
                    rustix::process::test_kill_process(pid),
                    Err(rustix::io::Errno::SRCH)
                )
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_left_over_versions_nothing_runs_are_removed() -> Result<(), Box<dyn std::error::Error>>
    {
        let temp = tempfile::tempdir()?;
        let cache = temp.path().join("cache");
        let plugin = cache.join("acme").join("release-tools");
        let version = |name: &str| -> std::io::Result<std::path::PathBuf> {
            let folder = plugin.join(name);
            fs::create_dir_all(folder.join("skills/release-notes"))?;
            fs::write(folder.join("skills/release-notes/SKILL.md"), "---\n---\n")?;
            Ok(folder)
        };
        let left = version("1.0.0")?;
        fs::write(left.join(".orphaned_at"), "1796630430763")?;
        let current = version("1.1.0")?;
        let running = version("0.9.0")?;
        fs::write(running.join(".orphaned_at"), "1")?;
        fs::create_dir_all(running.join(".in_use"))?;
        fs::write(
            running.join(".in_use").join(std::process::id().to_string()),
            "{}",
        )?;
        let ended = version("0.8.0")?;
        fs::write(ended.join(".orphaned_at"), "1")?;
        fs::create_dir_all(ended.join(".in_use"))?;
        let far_above_any_pid_in_use = "99999999";
        fs::write(ended.join(".in_use").join(far_above_any_pid_in_use), "{}")?;

        assert_eq!(remove_leftover_versions(&cache, "release-tools@acme"), 2);
        assert!(!left.exists() && !ended.exists());
        assert!(current.exists(), "the version Claude Code still uses stays");
        assert!(running.exists(), "a version a live process uses stays");
        assert_eq!(remove_leftover_versions(&cache, "../x@acme"), 0);

        fs::remove_dir_all(&current)?;
        fs::remove_dir_all(running.join(".in_use"))?;
        assert_eq!(remove_leftover_versions(&cache, "release-tools@acme"), 1);
        assert!(!plugin.exists(), "an emptied plugin folder goes");
        Ok(())
    }
}
