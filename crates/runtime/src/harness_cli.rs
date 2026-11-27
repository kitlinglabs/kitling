//! Running a harness's own command line to uninstall a plugin that moved into Kitling.
//!
//! It is the one step Kitling may not do by writing files.
//! The harness edits its own settings; Kitling never writes `enabledPlugins`. Only the
//! app runs it, after the user confirms.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use domain::harness::HarnessId;

/// How long `claude plugin uninstall` may run before its process group is killed.
const UNINSTALL_TIMEOUT: Duration = Duration::from_secs(60);
/// Most of each of its stdout and stderr kept; only the first line is ever shown.
const MAX_OUTPUT_BYTES: usize = 16 * 1024;

/// Why a plugin was not uninstalled.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub enum UninstallError {
    /// The harness has no command Kitling runs for this.
    #[error("{0} plugins are removed in {0} itself")]
    Unsupported(String),
    /// The id is not a plain `name@marketplace`.
    #[error("{0:?} is not a plugin id Kitling passes to a command")]
    NotPlain(String),
    /// The harness's command was not found.
    #[error("the {0} command was not found")]
    NotFound(&'static str),
    /// The command ran and failed; its first line of output, sanitised.
    #[error("{0}")]
    Failed(String),
}

/// Whether `id` is a plain plugin id: `name@marketplace`, each part letters, digits, `.`, `_`,
/// and `-`, starting with a letter or digit, so nothing in it reads as an option or a path.
#[must_use]
pub fn plain_plugin_id(id: &str) -> bool {
    let part = |text: &str| {
        text.starts_with(|character: char| character.is_ascii_alphanumeric())
            && text.len() <= 128
            && text
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "._-".contains(character))
    };
    id.split_once('@')
        .is_some_and(|(name, marketplace)| part(name) && part(marketplace))
}

/// The `claude` command, looked for on `PATH` and in its usual folders.
///
/// After `PATH` come where its installers put it under `home` (`~/.local/bin`,
/// `~/.claude/local`), then Homebrew's folders: an app started from the Dock has a short `PATH`.
#[must_use]
pub fn find_claude(path: Option<&std::ffi::OsStr>, home: Option<&Path>) -> Option<PathBuf> {
    harnesses::command_path::find_command("claude", path, home)
}

/// Uninstalls the user-scope plugin `id` from `harness` with the harness's own command.
///
/// That is `claude plugin uninstall <id> --scope user`, run directly (no shell) with `claude`
/// the command found. Waits for it to finish.
///
/// # Errors
///
/// Returns why nothing was uninstalled: a harness without such a command, an id that is not
/// plain, a missing command, or the command's failure.
pub fn uninstall_plugin(
    harness: HarnessId,
    id: &str,
    claude: Option<&Path>,
) -> Result<(), UninstallError> {
    if harness != HarnessId::ClaudeCode {
        return Err(UninstallError::Unsupported(
            harnesses::spec::display_name(harness).to_owned(),
        ));
    }
    if !plain_plugin_id(id) {
        return Err(UninstallError::NotPlain(domain::trust::visible_text(id)));
    }
    let claude = claude.ok_or(UninstallError::NotFound("claude"))?;
    let output = crate::process::run_with_deadline(
        Command::new(claude).args(["plugin", "uninstall", id, "--scope", "user"]),
        UNINSTALL_TIMEOUT,
        MAX_OUTPUT_BYTES,
    )
    .map_err(|error| UninstallError::Failed(error.to_string()))?;
    if output.status.success() {
        return Ok(());
    }
    let said = if output.stderr.is_empty() {
        &output.stdout
    } else {
        &output.stderr
    };
    let first = String::from_utf8_lossy(said)
        .lines()
        .find(|line| !line.trim().is_empty())
        .map_or_else(
            || format!("claude exited with {}", output.status),
            |line| domain::trust::remote_text(line.trim()),
        );
    Err(UninstallError::Failed(first))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn fake_claude(folder: &Path, script: &str) -> std::io::Result<PathBuf> {
        let path = folder.join("claude");
        std::fs::write(&path, script)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        Ok(path)
    }

    #[test]
    fn plugin_ids_are_plain_name_at_marketplace() {
        for id in ["release-tools@acme", "a1@b_2.c"] {
            assert!(plain_plugin_id(id), "{id}");
        }
        for id in [
            "",
            "tools",
            "-x@acme",
            "tools@-x",
            "a b@acme",
            "tools@acme@x",
            "../x@y",
        ] {
            assert!(!plain_plugin_id(id), "{id}");
        }
    }

    #[test]
    fn the_command_runs_with_the_id_and_user_scope() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let log = folder.path().join("args");
        let claude = fake_claude(
            folder.path(),
            &format!("#!/bin/sh\necho \"$@\" > '{}'\n", log.display()),
        )?;
        uninstall_plugin(HarnessId::ClaudeCode, "release-tools@acme", Some(&claude))?;
        assert_eq!(
            std::fs::read_to_string(&log)?.trim(),
            "plugin uninstall release-tools@acme --scope user"
        );
        Ok(())
    }

    #[test]
    fn a_failure_says_the_commands_first_line() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let claude = fake_claude(
            folder.path(),
            "#!/bin/sh\necho 'Plugin not found: x@acme' >&2\nexit 1\n",
        )?;
        assert_eq!(
            uninstall_plugin(HarnessId::ClaudeCode, "x@acme", Some(&claude)),
            Err(UninstallError::Failed("Plugin not found: x@acme".into()))
        );
        Ok(())
    }

    #[test]
    fn nothing_runs_for_an_unplain_id_another_harness_or_no_command() {
        let never = Path::new("/nonexistent/claude");
        assert!(matches!(
            uninstall_plugin(HarnessId::ClaudeCode, "--all@acme", Some(never)),
            Err(UninstallError::NotPlain(_))
        ));
        assert!(matches!(
            uninstall_plugin(HarnessId::Codex, "x@acme", Some(never)),
            Err(UninstallError::Unsupported(_))
        ));
        assert_eq!(
            uninstall_plugin(HarnessId::ClaudeCode, "x@acme", None),
            Err(UninstallError::NotFound("claude"))
        );
    }

    #[test]
    fn claude_is_found_on_path_or_in_its_install_folders() -> Result<(), Box<dyn std::error::Error>>
    {
        let home = tempfile::tempdir()?;
        let bin = home.path().join(".local/bin");
        std::fs::create_dir_all(&bin)?;
        let claude = fake_claude(&bin, "#!/bin/sh\n")?;
        assert_eq!(find_claude(None, Some(home.path())), Some(claude));
        let on_path = tempfile::tempdir()?;
        let first = fake_claude(on_path.path(), "#!/bin/sh\n")?;
        assert_eq!(
            find_claude(Some(on_path.path().as_os_str()), Some(home.path())),
            Some(first),
            "PATH comes first"
        );
        Ok(())
    }
}
