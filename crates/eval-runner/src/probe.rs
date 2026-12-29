//! Whether a harness can run trials here: it has a `[headless]` spec, its command is installed,
//! and its version is at least the spec's `min_version`.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use domain::harness::HarnessId;
use harnesses::command_path::find_command;
use harnesses::spec::HeadlessSpec;
use harnesses::spec::display_name;
use harnesses::trial::{Env, Next};

use super::environment::{command_path, login_environment};
use super::process::{self, Ending, Stdin};

const VERSION_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessSetup {
    pub harness: HarnessId,
    pub spec: &'static HeadlessSpec,
    pub command: PathBuf,
    pub version: String,
    pub user_configuration: Option<PathBuf>,
}

#[derive(Clone, Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("{} has no headless mode Kitling runs yet", display_name(*.harness))]
    NoHeadlessMode { harness: HarnessId },
    #[error("the {command} command isn't installed")]
    NotInstalled { harness: HarnessId, command: String },
    #[error("{} {found} is older than {minimum}, the oldest version checked", display_name(*.harness))]
    TooOld {
        harness: HarnessId,
        found: String,
        minimum: String,
    },
    #[error("{}'s version couldn't be read: {source}", display_name(*.harness))]
    VersionCommand {
        harness: HarnessId,
        #[source]
        source: Arc<std::io::Error>,
    },
    #[error("{} didn't report a version", display_name(*.harness))]
    VersionUnreadable { harness: HarnessId },
}

pub fn probe(harness: HarnessId, env: Env<'_>) -> Result<HarnessSetup, ProbeError> {
    probe_within(harness, env, VERSION_TIMEOUT)
}

fn probe_within(
    harness: HarnessId,
    env: Env<'_>,
    version_timeout: Duration,
) -> Result<HarnessSetup, ProbeError> {
    let spec = harnesses::spec::registry::HarnessRegistry::current()
        .spec(harness)
        .and_then(|spec| spec.headless.as_ref())
        .ok_or(ProbeError::NoHeadlessMode { harness })?;
    let home = env("HOME").map(PathBuf::from);
    let command =
        find_command(&spec.command, env("PATH").as_deref(), home.as_deref()).ok_or_else(|| {
            ProbeError::NotInstalled {
                harness,
                command: spec.command.clone(),
            }
        })?;
    let probe_home = tempfile::tempdir().map_err(|source| ProbeError::VersionCommand {
        harness,
        source: Arc::new(source),
    })?;
    let mut version_command = Command::new(&command);
    version_command
        .args(&spec.version_args)
        .env_clear()
        .env("PATH", command_path(&command, env))
        .env("HOME", probe_home.path())
        .env("XDG_CONFIG_HOME", probe_home.path().join(".config"))
        .env("XDG_DATA_HOME", probe_home.path().join(".local/share"));
    let mut stdout = String::new();
    let finished = process::run(
        &mut version_command,
        Stdin::Null,
        version_timeout,
        &AtomicBool::new(false),
        |line| {
            stdout.push_str(line);
            stdout.push('\n');
            Next::Continue
        },
    )
    .map_err(|source| ProbeError::VersionCommand {
        harness,
        source: Arc::new(source),
    })?;
    // Some harnesses (Pi) print their version to stderr.
    let version = parse_version(&format!("{stdout}\n{}", finished.stderr))
        .ok_or(ProbeError::VersionUnreadable { harness })?;
    if let Some(minimum) = &spec.min_version
        && version_key(&version) < version_key(minimum)
    {
        return Err(ProbeError::TooOld {
            harness,
            found: version,
            minimum: minimum.clone(),
        });
    }
    Ok(HarnessSetup {
        harness,
        spec,
        command,
        version,
        user_configuration: harnesses::trial::delivery::user_configuration_root(harness, env),
    })
}

const LOGIN_CHECK_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SignIn {
    SignedIn,
    SignedOut,
    Unknown,
}

#[must_use]
pub fn signed_in(setup: &HarnessSetup, env: Env<'_>) -> SignIn {
    signed_in_within(setup, env, LOGIN_CHECK_TIMEOUT)
}

pub(super) fn signed_in_within(
    setup: &HarnessSetup,
    env: Env<'_>,
    check_timeout: Duration,
) -> SignIn {
    if setup.spec.login_check_args.is_empty() {
        return SignIn::Unknown;
    }
    let mut check = Command::new(&setup.command);
    check
        .args(&setup.spec.login_check_args)
        .env_clear()
        .envs(login_environment(setup.harness, &setup.command, env));
    match process::run(
        &mut check,
        Stdin::Null,
        check_timeout,
        &AtomicBool::new(false),
        |_| Next::Continue,
    ) {
        // A check stopped at its timeout has a status too, but never answered.
        Ok(finished) if finished.ending == Ending::Exited => {
            match finished.status.and_then(|status| status.code()) {
                Some(0) => SignIn::SignedIn,
                // The command, or the interpreter it names, couldn't be run.
                Some(126 | 127) | None => SignIn::Unknown,
                Some(_) => SignIn::SignedOut,
            }
        }
        Ok(_) | Err(_) => SignIn::Unknown,
    }
}

#[must_use]
fn parse_version(text: &str) -> Option<String> {
    text.split(|character: char| !(character.is_ascii_digit() || character == '.'))
        .find(|token| token.split('.').filter(|part| !part.is_empty()).count() >= 3)
        .map(|token| token.trim_matches('.').to_owned())
}

fn version_key(version: &str) -> Vec<u64> {
    version
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_read_from_banners_and_compared_numerically() {
        assert_eq!(
            parse_version("2.1.330 (Claude Code)\n").as_deref(),
            Some("2.1.330")
        );
        assert_eq!(
            parse_version("codex-cli 0.144.5").as_deref(),
            Some("0.144.5")
        );
        assert_eq!(parse_version("no version"), None);
        assert!(version_key("0.144.5") > version_key("0.140.0"));
        assert!(version_key("2.1.330") > version_key("2.1.300"));
        assert!(version_key("2.1.99") < version_key("2.1.300"));
    }

    fn fake_codex(folder: &std::path::Path, body: &str) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt as _;
        let path = folder.join("codex");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n"))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
    }

    #[test]
    fn a_probe_reads_the_version_and_the_users_folder_from_the_given_environment()
    -> Result<(), Box<dyn std::error::Error>> {
        let bin = tempfile::tempdir()?;
        let home = tempfile::tempdir()?;
        fake_codex(bin.path(), "echo 'codex-cli 0.144.5'")?;
        let env = |name: &str| -> Option<std::ffi::OsString> {
            match name {
                "PATH" => Some(bin.path().as_os_str().to_owned()),
                "HOME" => Some(home.path().as_os_str().to_owned()),
                "CODEX_HOME" => Some("/custom/codex".into()),
                _ => None,
            }
        };
        let setup = probe(HarnessId::Codex, &env)?;
        assert_eq!(
            (
                setup.version.as_str(),
                setup.command,
                setup.user_configuration
            ),
            (
                "0.144.5",
                bin.path().join("codex"),
                Some(PathBuf::from("/custom/codex"))
            )
        );

        fake_codex(bin.path(), "echo 'codex-cli 0.1.0'")?;
        assert!(matches!(
            probe(HarnessId::Codex, &env),
            Err(ProbeError::TooOld {
                harness: HarnessId::Codex,
                ..
            })
        ));
        Ok(())
    }

    /// Opened from the Dock, the app has a short `PATH` that holds neither the harness nor the
    /// Node its script starts with.
    #[test]
    fn a_harness_script_finds_its_interpreter_off_the_apps_path()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt as _;
        let home = tempfile::tempdir()?;
        let bin = home.path().join(".npm-global/bin");
        std::fs::create_dir_all(&bin)?;
        for (name, script) in [
            ("codex", "#!/usr/bin/env kitling-fake-node\n"),
            ("kitling-fake-node", "#!/bin/sh\necho 'codex-cli 0.144.5'\n"),
        ] {
            let path = bin.join(name);
            std::fs::write(&path, script)?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        }
        let env = |name: &str| -> Option<std::ffi::OsString> {
            match name {
                "PATH" => Some("/usr/bin:/bin".into()),
                "HOME" => Some(home.path().as_os_str().to_owned()),
                _ => None,
            }
        };
        let setup = probe(HarnessId::Codex, &env)?;
        assert_eq!(
            (setup.version.as_str(), setup.command.clone()),
            ("0.144.5", bin.join("codex"))
        );
        assert_eq!(signed_in(&setup, &env), SignIn::SignedIn);
        Ok(())
    }

    #[test]
    fn a_version_command_that_hangs_is_stopped() -> Result<(), Box<dyn std::error::Error>> {
        let bin = tempfile::tempdir()?;
        let home = tempfile::tempdir()?;
        fake_codex(bin.path(), "exec sleep 30")?;
        let env = |name: &str| -> Option<std::ffi::OsString> {
            match name {
                "PATH" => Some(bin.path().as_os_str().to_owned()),
                "HOME" => Some(home.path().as_os_str().to_owned()),
                _ => None,
            }
        };
        let started = std::time::Instant::now();
        let result = probe_within(HarnessId::Codex, &env, Duration::from_millis(200));
        assert!(
            matches!(
                result,
                Err(ProbeError::VersionUnreadable {
                    harness: HarnessId::Codex
                })
            ),
            "{result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        Ok(())
    }

    #[test]
    fn a_probe_does_not_write_to_the_real_home() -> Result<(), Box<dyn std::error::Error>> {
        let bin = tempfile::tempdir()?;
        let home = tempfile::tempdir()?;
        fake_codex(
            bin.path(),
            "/bin/mkdir -p \"$HOME/.codex/tmp\" && echo 'codex-cli 0.144.5'",
        )?;
        let env = |name: &str| -> Option<std::ffi::OsString> {
            match name {
                "PATH" => Some(bin.path().as_os_str().to_owned()),
                "HOME" => Some(home.path().as_os_str().to_owned()),
                _ => None,
            }
        };
        let setup = probe(HarnessId::Codex, &env)?;
        assert_eq!(setup.version, "0.144.5");
        assert!(
            !home.path().join(".codex").exists(),
            "version probe polluted real HOME"
        );
        Ok(())
    }
}
