//! Running a harness's own tools to uninstall one of its plugins, or to turn one skill of a
//! plugin off or on.
//!
//! Kitling never writes a harness's plugin records or settings (`enabledPlugins`,
//! `config.toml`): the harness's own command or app server changes them. Only the app runs
//! them, and never in a sandboxed process.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use domain::harness::HarnessId;

/// How long an uninstall may run before its process group is killed.
const UNINSTALL_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a harness's app server may take to turn a skill off or on.
const SWITCH_TIMEOUT: Duration = Duration::from_secs(30);
/// Most of each of its stdout and stderr kept; only the first line is ever shown.
const MAX_OUTPUT_BYTES: usize = 16 * 1024;
/// Most of an app server's stdout read while waiting for its answer.
const MAX_SERVER_OUTPUT_BYTES: u64 = 4 * 1024 * 1024;
/// The id of the request that turns the skill off or on.
const SWITCH_REQUEST: u64 = 2;

/// Why a harness's own tool did not change a plugin.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub enum HarnessCommandError {
    /// The harness has no command Kitling runs for this.
    #[error("Kitling can't change this in {0}")]
    Unsupported(String),
    /// The id or name is not plain (`name@marketplace`, `plugin:skill`).
    #[error("{0:?} is not a name Kitling passes to a harness")]
    NotPlain(String),
    #[error("the {0} command was not found")]
    NotFound(&'static str),
    /// The command ran and failed; its first line of output, sanitised.
    #[error("{0}")]
    Failed(String),
}

/// The program of `harness`'s own command line: the first command its spec detects it by. `None`
/// for a harness Kitling knows no plugin command of, so a program a user's own spec names is
/// never run.
fn program(harness: HarnessId) -> Option<&'static str> {
    let switches_skills = matches!(harness, HarnessId::Gemini | HarnessId::Copilot);
    if !can_uninstall_plugins(harness) && !switches_skills {
        return None;
    }
    harnesses::spec::spec(harness)
        .detect
        .commands
        .first()
        .map(String::as_str)
}

/// How a harness's command names the plugin it uninstalls.
#[derive(Clone, Copy)]
enum PluginArgument {
    /// The whole `name@marketplace` id.
    Id,
    /// Only the name before `@`: the harness has no marketplaces (Antigravity knows a plugin by
    /// its folder's name).
    Name,
}

/// The command a harness uninstalls a user-scope plugin with.
struct UninstallCommand {
    before: &'static [&'static str],
    plugin: PluginArgument,
    after: &'static [&'static str],
}

/// `harness`'s uninstall command; `None` for a harness Kitling runs no command for.
const fn uninstall_command(harness: HarnessId) -> Option<UninstallCommand> {
    match harness {
        HarnessId::ClaudeCode => Some(UninstallCommand {
            before: &["plugin", "uninstall"],
            plugin: PluginArgument::Id,
            after: &["--scope", "user"],
        }),
        HarnessId::Codex => Some(UninstallCommand {
            before: &["plugin", "remove"],
            plugin: PluginArgument::Id,
            after: &[],
        }),
        HarnessId::Antigravity => Some(UninstallCommand {
            before: &["plugin", "uninstall"],
            plugin: PluginArgument::Name,
            after: &[],
        }),
        _ => None,
    }
}

/// Whether Kitling can uninstall `harness`'s plugins with the harness's own command.
#[must_use]
pub const fn can_uninstall_plugins(harness: HarnessId) -> bool {
    uninstall_command(harness).is_some()
}

/// Whether `id` is a plain plugin id: `name@marketplace`, each part letters, digits, `.`, `_`,
/// and `-`, starting with a letter or digit, so nothing in it reads as an option or a path.
#[must_use]
pub fn plain_plugin_id(id: &str) -> bool {
    id.split_once('@')
        .is_some_and(|(name, marketplace)| plain_part(name) && plain_part(marketplace))
}

/// Whether `name` is a plain plugin skill name for `harness`: Codex's `plugin:skill`, or Gemini
/// CLI's, Copilot CLI's and Amp's bare skill name, each part as in [`plain_plugin_id`].
#[must_use]
pub fn plain_skill_name(harness: HarnessId, name: &str) -> bool {
    match harness {
        HarnessId::Codex => name
            .split_once(':')
            .is_some_and(|(plugin, skill)| plain_part(plugin) && plain_part(skill)),
        HarnessId::Gemini | HarnessId::Copilot | HarnessId::Amp => plain_part(name),
        _ => false,
    }
}

fn plain_part(text: &str) -> bool {
    text.starts_with(|character: char| character.is_ascii_alphanumeric())
        && text.len() <= 128
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "._-".contains(character))
}

/// Whether `harness` can turn one skill of a plugin off while the rest stays on.
///
/// Codex does through its app server, Gemini CLI through `gemini skills disable`, and Copilot
/// CLI through `copilot skill disable`. Amp has no switch, but Kitling hides a plugin's skill
/// behind a placeholder in Amp's own folder (`harnesses::skill_placeholders`, not run here).
/// Claude Code has no switch for a plugin's skill.
#[must_use]
pub const fn can_switch_plugin_skills(harness: HarnessId) -> bool {
    matches!(
        harness,
        HarnessId::Codex | HarnessId::Gemini | HarnessId::Copilot | HarnessId::Amp
    )
}

/// `harness`'s command, looked for on `PATH` and in the folders
/// [`harnesses::command_path::find_command`] searches.
#[must_use]
pub fn find_command(
    harness: HarnessId,
    path: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    let name = program(harness)?;
    harnesses::command_path::find_command(name, path, home)
}

/// `program`, a harness's own, with the `PATH` its script needs: this process's is short when
/// the app was opened from the Dock.
fn harness_command(program: &Path) -> Command {
    let home = std::env::var_os("HOME");
    let mut command = Command::new(program);
    command.env(
        "PATH",
        harnesses::command_path::child_path(
            program,
            std::env::var_os("PATH").as_deref(),
            home.as_deref().map(Path::new),
        ),
    );
    command
}

/// Uninstalls the user-scope plugin `id` from `harness` with the harness's own command.
///
/// That is `claude plugin uninstall <id> --scope user`, `codex plugin remove <id>`, or
/// `agy plugin uninstall <name>` (the id's name alone), run directly (no shell) with `command`
/// the program found. Waits for it to finish.
///
/// # Errors
///
/// Returns why nothing was uninstalled: a harness without such a command, an id that is not
/// plain, a missing command, or the command's failure.
pub fn uninstall_plugin(
    harness: HarnessId,
    id: &str,
    command: Option<&Path>,
) -> Result<(), HarnessCommandError> {
    let Some((uninstall, program)) = uninstall_command(harness).zip(program(harness)) else {
        return Err(HarnessCommandError::Unsupported(
            harnesses::spec::display_name(harness).to_owned(),
        ));
    };
    if !plain_plugin_id(id) {
        return Err(HarnessCommandError::NotPlain(domain::trust::visible_text(
            id,
        )));
    }
    let command = command.ok_or(HarnessCommandError::NotFound(program))?;
    let plugin = match uninstall.plugin {
        PluginArgument::Id => id,
        PluginArgument::Name => id.split_once('@').map_or(id, |(name, _)| name),
    };
    let output = crate::process::run_with_deadline(
        harness_command(command)
            .args(uninstall.before)
            .arg(plugin)
            .args(uninstall.after),
        UNINSTALL_TIMEOUT,
        MAX_OUTPUT_BYTES,
    )
    .map_err(|error| HarnessCommandError::Failed(error.to_string()))?;
    if output.status.success() {
        return Ok(());
    }
    Err(HarnessCommandError::Failed(first_line(&output, program)))
}

/// What a command that failed said: the first line of its stderr, else of its stdout, made
/// visible, else how it exited.
fn first_line(output: &crate::process::Bounded, name: &str) -> String {
    let said = if output.stderr.is_empty() {
        &output.stdout
    } else {
        &output.stderr
    };
    String::from_utf8_lossy(said)
        .lines()
        .find(|line| !line.trim().is_empty())
        .map_or_else(
            || format!("{name} exited with {}", output.status),
            |line| domain::trust::remote_text(line.trim()),
        )
}

/// Turns the plugin skill `name` of `harness` off or on with the harness's own tools.
///
/// Codex: `codex app-server`, asked over stdio for `skills/config/write` with the name
/// (`plugin:skill`) and `enabled`; Codex writes its own `[[skills.config]]` entry (and removes
/// it again when the skill is turned back on). Gemini CLI: `gemini skills disable <name>
/// --scope user` or `gemini skills enable <name>`, which edit `skills.disabled` in its
/// settings. Copilot CLI: `copilot skill disable <name>` or `copilot skill enable <name>`, which
/// edit `disabledSkills` in its settings. Waits for the answer, then stops the harness.
///
/// # Errors
///
/// Returns why the skill was not switched: a harness without such a switch, a name that is not
/// plain, a missing command, or the harness's failure or silence.
pub fn switch_plugin_skill(
    harness: HarnessId,
    name: &str,
    enabled: bool,
    command: Option<&Path>,
) -> Result<(), HarnessCommandError> {
    let Some(program) = program(harness).filter(|_| can_switch_plugin_skills(harness)) else {
        return Err(HarnessCommandError::Unsupported(
            harnesses::spec::display_name(harness).to_owned(),
        ));
    };
    if !plain_skill_name(harness, name) {
        return Err(HarnessCommandError::NotPlain(domain::trust::visible_text(
            name,
        )));
    }
    let command = command.ok_or(HarnessCommandError::NotFound(program))?;
    match harness {
        HarnessId::Gemini => return switch_gemini_skill(command, name, enabled),
        HarnessId::Copilot => return switch_copilot_skill(command, name, enabled),
        _ => {}
    }
    let requests = [
        serde_json::json!({
            "id": 1,
            "method": "initialize",
            "params": {"clientInfo": {"name": "kitling", "version": env!("CARGO_PKG_VERSION")}},
        }),
        serde_json::json!({"method": "initialized"}),
        serde_json::json!({
            "id": SWITCH_REQUEST,
            "method": "skills/config/write",
            "params": {"name": name, "enabled": enabled},
        }),
    ];
    let answer = ask_app_server(harness_command(command).arg("app-server"), &requests)?;
    if let Some(error) = answer.get("error") {
        let message = error
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("codex app-server refused the change");
        return Err(HarnessCommandError::Failed(domain::trust::remote_text(
            message,
        )));
    }
    match answer
        .pointer("/result/effectiveEnabled")
        .and_then(serde_json::Value::as_bool)
    {
        Some(now) if now == enabled => Ok(()),
        Some(_) => Err(HarnessCommandError::Failed(format!(
            "Codex still has the skill turned {}",
            if enabled { "off" } else { "on" }
        ))),
        None => Err(HarnessCommandError::Failed(
            "codex app-server gave no answer Kitling understands".to_owned(),
        )),
    }
}

/// `gemini skills disable <name> --scope user`, or `gemini skills enable <name>` (which takes
/// the name out of every settings file's list). Gemini exits 0 even when it refuses, so only an
/// answer naming the skill (`Skill "<name>" …`) counts as done.
fn switch_gemini_skill(
    command: &Path,
    name: &str,
    enabled: bool,
) -> Result<(), HarnessCommandError> {
    let mut gemini = harness_command(command);
    gemini.args(["skills", if enabled { "enable" } else { "disable" }, name]);
    if !enabled {
        gemini.args(["--scope", "user"]);
    }
    let output = crate::process::run_with_deadline(&mut gemini, SWITCH_TIMEOUT, MAX_OUTPUT_BYTES)
        .map_err(|error| HarnessCommandError::Failed(error.to_string()))?;
    let answered = String::from_utf8_lossy(&output.stdout)
        .lines()
        .chain(String::from_utf8_lossy(&output.stderr).lines())
        .any(|line| line.trim_start().starts_with(&format!("Skill \"{name}\"")));
    if output.status.success() && answered {
        return Ok(());
    }
    Err(HarnessCommandError::Failed(first_line(&output, "gemini")))
}

/// `copilot skill disable <name>` or `copilot skill enable <name>`. Copilot exits 0 and still
/// records the name when no skill has it (a warning), so only its answer for the skill
/// (`Disabled skill "<name>".`, `Enabled skill "<name>".`) counts as done.
fn switch_copilot_skill(
    command: &Path,
    name: &str,
    enabled: bool,
) -> Result<(), HarnessCommandError> {
    let output = crate::process::run_with_deadline(
        harness_command(command).args(["skill", if enabled { "enable" } else { "disable" }, name]),
        SWITCH_TIMEOUT,
        MAX_OUTPUT_BYTES,
    )
    .map_err(|error| HarnessCommandError::Failed(error.to_string()))?;
    let done = format!(
        "{} skill \"{name}\"",
        if enabled { "Enabled" } else { "Disabled" }
    );
    let answered = String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line.trim_start().starts_with(&done));
    if output.status.success() && answered {
        return Ok(());
    }
    Err(HarnessCommandError::Failed(first_line(&output, "copilot")))
}

/// Starts an app server, sends `requests` one JSON line each, and returns its answer to
/// [`SWITCH_REQUEST`]. The server runs in its own process group, which is killed once the
/// answer arrives, the server stops, or [`SWITCH_TIMEOUT`] passes.
fn ask_app_server(
    command: &mut Command,
    requests: &[serde_json::Value],
) -> Result<serde_json::Value, HarnessCommandError> {
    let failed = |error: std::io::Error| HarnessCommandError::Failed(error.to_string());
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut group = crate::process::ChildGroup::spawn(command).map_err(failed)?;
    let stderr =
        crate::process::read_in_background(group.child_mut().stderr.take(), MAX_OUTPUT_BYTES);
    let (lines, answers) = mpsc::channel();
    if let Some(stdout) = group.child_mut().stdout.take() {
        std::thread::spawn(move || {
            for line in BufReader::new(stdout.take(MAX_SERVER_OUTPUT_BYTES)).lines() {
                let Ok(line) = line else { break };
                if lines.send(line).is_err() {
                    break;
                }
            }
        });
    }
    let mut stdin = group.child_mut().stdin.take();
    let sent = stdin.as_mut().map_or(Ok(()), |stdin| {
        requests
            .iter()
            .try_for_each(|request| writeln!(stdin, "{request}"))
            .and_then(|()| stdin.flush())
    });
    let started = Instant::now();
    let mut answer = None;
    if sent.is_ok() {
        while let Some(left) = SWITCH_TIMEOUT.checked_sub(started.elapsed()) {
            let Ok(line) = answers.recv_timeout(left) else {
                break;
            };
            let Ok(message) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            if message.get("id").and_then(serde_json::Value::as_u64) == Some(SWITCH_REQUEST) {
                answer = Some(message);
                break;
            }
        }
    }
    drop(stdin);
    let _ = group.finish();
    if let Some(answer) = answer {
        return Ok(answer);
    }
    let said = stderr
        .recv_timeout(Duration::from_secs(1))
        .unwrap_or_default();
    Err(HarnessCommandError::Failed(
        String::from_utf8_lossy(&said)
            .lines()
            .find(|line| !line.trim().is_empty())
            .map_or_else(
                || {
                    if started.elapsed() >= SWITCH_TIMEOUT {
                        "codex app-server did not answer in time".to_owned()
                    } else {
                        "codex app-server stopped without answering".to_owned()
                    }
                },
                |line| domain::trust::remote_text(line.trim()),
            ),
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn fake_command(folder: &Path, name: &str, script: &str) -> std::io::Result<PathBuf> {
        let path = folder.join(name);
        std::fs::write(&path, script)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        Ok(path)
    }

    #[test]
    fn plugin_ids_are_plain_name_at_marketplace() {
        for id in ["release-tools@acme", "a1@b_2.c", "rust-skills@rust-skills"] {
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
    fn each_harness_runs_its_own_command_with_the_id() -> Result<(), Box<dyn std::error::Error>> {
        for (harness, name, expected) in [
            (
                HarnessId::ClaudeCode,
                "claude",
                "plugin uninstall rust-skills@rust-skills --scope user",
            ),
            (
                HarnessId::Codex,
                "codex",
                "plugin remove rust-skills@rust-skills",
            ),
            // Antigravity has no marketplaces: it uninstalls a plugin by its folder's name.
            (
                HarnessId::Antigravity,
                "agy",
                "plugin uninstall rust-skills",
            ),
        ] {
            let folder = tempfile::tempdir()?;
            let log = folder.path().join("args");
            let command = fake_command(
                folder.path(),
                name,
                &format!("#!/bin/sh\necho \"$@\" > '{}'\n", log.display()),
            )?;
            uninstall_plugin(harness, "rust-skills@rust-skills", Some(&command))?;
            assert_eq!(std::fs::read_to_string(&log)?.trim(), expected, "{name}");
        }
        Ok(())
    }

    /// npm installs a harness as a script whose interpreter is often only beside it, off the
    /// `PATH` this process has.
    #[test]
    fn a_harness_script_finds_the_interpreter_beside_it() -> Result<(), Box<dyn std::error::Error>>
    {
        let folder = tempfile::tempdir()?;
        let script = "#!/usr/bin/env kitling-fake-node\n";
        fake_command(
            folder.path(),
            "kitling-fake-node",
            "#!/bin/sh\nshift\ncase \"$1 $2\" in\n  'skills disable') echo \"Skill \\\"$3\\\" disabled\";;\n  'skill disable') echo \"Disabled skill \\\"$3\\\".\";;\n  app-server*) while read -r line; do case \"$line\" in *skills/config/write*) echo '{\"id\":2,\"result\":{\"effectiveEnabled\":false}}';; esac; done;;\nesac\n",
        )?;
        let claude = fake_command(folder.path(), "claude", script)?;
        assert_eq!(
            uninstall_plugin(HarnessId::ClaudeCode, "x@acme", Some(&claude)),
            Ok(())
        );
        for (harness, name, skill) in [
            (HarnessId::Codex, "codex", "tools:review"),
            (HarnessId::Gemini, "gemini", "review"),
            (HarnessId::Copilot, "copilot", "review"),
        ] {
            let command = fake_command(folder.path(), name, script)?;
            assert_eq!(
                switch_plugin_skill(harness, skill, false, Some(&command)),
                Ok(()),
                "{name}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_failure_says_the_commands_first_line() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let claude = fake_command(
            folder.path(),
            "claude",
            "#!/bin/sh\necho 'Plugin not found: x@acme' >&2\nexit 1\n",
        )?;
        assert_eq!(
            uninstall_plugin(HarnessId::ClaudeCode, "x@acme", Some(&claude)),
            Err(HarnessCommandError::Failed(
                "Plugin not found: x@acme".into()
            ))
        );
        Ok(())
    }

    #[test]
    fn nothing_runs_for_an_unplain_id_another_harness_or_no_command() {
        let never = Path::new("/nonexistent/claude");
        assert!(matches!(
            uninstall_plugin(HarnessId::ClaudeCode, "--all@acme", Some(never)),
            Err(HarnessCommandError::NotPlain(_))
        ));
        assert!(matches!(
            uninstall_plugin(HarnessId::Cursor, "x@acme", Some(never)),
            Err(HarnessCommandError::Unsupported(_))
        ));
        assert_eq!(
            uninstall_plugin(HarnessId::Codex, "x@acme", None),
            Err(HarnessCommandError::NotFound("codex"))
        );
    }

    #[test]
    fn only_a_harness_with_a_plugin_command_has_a_program() {
        for harness in HarnessId::BUILT_IN {
            let expected = match harness {
                HarnessId::ClaudeCode => Some("claude"),
                HarnessId::Codex => Some("codex"),
                HarnessId::Gemini => Some("gemini"),
                HarnessId::Copilot => Some("copilot"),
                HarnessId::Antigravity => Some("agy"),
                _ => None,
            };
            assert_eq!(program(harness), expected, "{harness}");
        }
    }

    #[test]
    fn the_command_is_found_on_path_or_in_its_install_folders()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let bin = home.path().join(".local/bin");
        std::fs::create_dir_all(&bin)?;
        let claude = fake_command(&bin, "claude", "#!/bin/sh\n")?;
        assert_eq!(
            find_command(HarnessId::ClaudeCode, None, Some(home.path())),
            Some(claude)
        );
        let on_path = tempfile::tempdir()?;
        let first = fake_command(on_path.path(), "claude", "#!/bin/sh\n")?;
        assert_eq!(
            find_command(
                HarnessId::ClaudeCode,
                Some(on_path.path().as_os_str()),
                Some(home.path())
            ),
            Some(first),
            "PATH comes first"
        );
        assert_eq!(
            find_command(HarnessId::Cursor, None, Some(home.path())),
            None
        );
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod switch_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    /// A `codex` that logs its arguments and every line it is sent, and answers the switch
    /// request with `answer`.
    fn fake_codex(folder: &Path, answer: &str) -> std::io::Result<PathBuf> {
        let path = folder.join("codex");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\necho \"$@\" > '{folder}/args'\nwhile read -r line; do\n  echo \"$line\" >> '{folder}/sent'\n  case \"$line\" in *skills/config/write*) echo '{{\"method\":\"note\"}}'; echo '{answer}';; esac\ndone\n",
                folder = folder.display(),
            ),
        )?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        Ok(path)
    }

    #[test]
    fn codex_turns_one_plugin_skill_off_through_its_app_server()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let codex = fake_codex(
            folder.path(),
            r#"{"id":2,"result":{"effectiveEnabled":false}}"#,
        )?;
        switch_plugin_skill(
            HarnessId::Codex,
            "rust-skills:m01-ownership",
            false,
            Some(&codex),
        )?;
        assert_eq!(
            std::fs::read_to_string(folder.path().join("args"))?.trim(),
            "app-server"
        );
        let sent = std::fs::read_to_string(folder.path().join("sent"))?
            .lines()
            .map(serde_json::from_str::<serde_json::Value>)
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(
            sent.iter()
                .map(|message| message["method"].as_str().unwrap_or_default())
                .collect::<Vec<_>>(),
            ["initialize", "initialized", "skills/config/write"]
        );
        assert_eq!(
            sent[2]["params"],
            serde_json::json!({"name": "rust-skills:m01-ownership", "enabled": false})
        );
        Ok(())
    }

    #[test]
    fn a_refusal_or_a_server_that_cannot_start_says_why() -> Result<(), Box<dyn std::error::Error>>
    {
        let folder = tempfile::tempdir()?;
        let refusing = fake_codex(
            folder.path(),
            r#"{"id":2,"error":{"code":-32600,"message":"config.toml is read-only"}}"#,
        )?;
        assert_eq!(
            switch_plugin_skill(HarnessId::Codex, "a:b", false, Some(&refusing)),
            Err(HarnessCommandError::Failed(
                "config.toml is read-only".into()
            ))
        );
        let unchanged = fake_codex(
            folder.path(),
            r#"{"id":2,"result":{"effectiveEnabled":true}}"#,
        )?;
        assert_eq!(
            switch_plugin_skill(HarnessId::Codex, "a:b", false, Some(&unchanged)),
            Err(HarnessCommandError::Failed(
                "Codex still has the skill turned on".into()
            ))
        );
        let old = folder.path().join("old-codex");
        std::fs::write(
            &old,
            "#!/bin/sh\necho \"error: unrecognized subcommand 'app-server'\" >&2\nexit 2\n",
        )?;
        std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o755))?;
        assert_eq!(
            switch_plugin_skill(HarnessId::Codex, "a:b", true, Some(&old)),
            Err(HarnessCommandError::Failed(
                "error: unrecognized subcommand 'app-server'".into()
            ))
        );
        Ok(())
    }

    #[test]
    fn nothing_runs_for_claude_code_or_an_unplain_name() {
        let never = Path::new("/nonexistent/codex");
        assert!(matches!(
            switch_plugin_skill(HarnessId::ClaudeCode, "a:b", false, Some(never)),
            Err(HarnessCommandError::Unsupported(_))
        ));
        for name in ["a", "a:b:c", "-a:b", "a:b c", "a:../b"] {
            assert!(
                matches!(
                    switch_plugin_skill(HarnessId::Codex, name, false, Some(never)),
                    Err(HarnessCommandError::NotPlain(_))
                ),
                "{name}"
            );
        }
    }
}

#[cfg(all(test, unix))]
mod gemini_switch_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    /// A `gemini` that logs its arguments and prints `answer`.
    fn fake_gemini(folder: &Path, answer: &str) -> std::io::Result<PathBuf> {
        let path = folder.join("gemini");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\necho \"$@\" > '{}/args'\necho '{answer}'\n",
                folder.display()
            ),
        )?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        Ok(path)
    }

    #[test]
    fn gemini_turns_a_skill_off_for_the_user_and_on_everywhere()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let args = || std::fs::read_to_string(folder.path().join("args"));
        let gemini = fake_gemini(
            folder.path(),
            r#"Skill "release-notes" disabled by adding it to the disabled list in user (~/.gemini/settings.json) settings."#,
        )?;
        switch_plugin_skill(HarnessId::Gemini, "release-notes", false, Some(&gemini))?;
        assert_eq!(args()?.trim(), "skills disable release-notes --scope user");
        let gemini = fake_gemini(
            folder.path(),
            r#"Skill "release-notes" is already enabled."#,
        )?;
        switch_plugin_skill(HarnessId::Gemini, "release-notes", true, Some(&gemini))?;
        assert_eq!(args()?.trim(), "skills enable release-notes");
        Ok(())
    }

    /// Gemini exits 0 when it refuses, so an answer that does not name the skill is a failure,
    /// in its own words.
    #[test]
    fn a_gemini_answer_that_does_not_name_the_skill_is_a_failure()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let gemini = fake_gemini(folder.path(), "Invalid settings scope: user")?;
        assert_eq!(
            switch_plugin_skill(HarnessId::Gemini, "release-notes", false, Some(&gemini)),
            Err(HarnessCommandError::Failed(
                "Invalid settings scope: user".into()
            ))
        );
        assert!(matches!(
            switch_plugin_skill(HarnessId::Gemini, "acme:notes", false, Some(&gemini)),
            Err(HarnessCommandError::NotPlain(_))
        ));
        assert_eq!(
            switch_plugin_skill(HarnessId::Gemini, "notes", false, None),
            Err(HarnessCommandError::NotFound("gemini"))
        );
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod copilot_switch_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn fake_copilot(folder: &Path, answer: &str) -> std::io::Result<PathBuf> {
        let path = folder.join("copilot");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\necho \"$@\" > '{}/args'\necho '{answer}'\n",
                folder.display()
            ),
        )?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        Ok(path)
    }

    /// Answers as Copilot CLI 1.0.122 gives them; one for a name no skill has is a failure,
    /// though Copilot exits 0.
    #[test]
    fn copilot_switches_a_skill_by_name_and_a_warning_is_a_failure()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let args = || std::fs::read_to_string(folder.path().join("args"));
        let copilot = fake_copilot(folder.path(), r#"Disabled skill "release-notes"."#)?;
        switch_plugin_skill(HarnessId::Copilot, "release-notes", false, Some(&copilot))?;
        assert_eq!(args()?.trim(), "skill disable release-notes");
        let copilot = fake_copilot(folder.path(), r#"Enabled skill "release-notes"."#)?;
        switch_plugin_skill(HarnessId::Copilot, "release-notes", true, Some(&copilot))?;
        assert_eq!(args()?.trim(), "skill enable release-notes");

        let warning = r#"Warning: no skill named "notes" is currently configured, so no active skill was disabled."#;
        let copilot = fake_copilot(folder.path(), warning)?;
        assert_eq!(
            switch_plugin_skill(HarnessId::Copilot, "notes", false, Some(&copilot)),
            Err(HarnessCommandError::Failed(warning.into()))
        );
        Ok(())
    }
}
