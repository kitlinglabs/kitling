//! The child environment of a trial: an allowlist, never the app's whole environment
//! (docs/evals-plan.md, Runner).
//!
//! The child gets `PATH` (with the stand-ins first), `LANG`, `LC_ALL`, `TERM`, `TMPDIR`, `USER`
//! and `LOGNAME`, every `isolate_env` variable pointing into the trial home, and the harness's
//! auth variables. `HOME` is the trial home when the spec isolates it, else the user's own (a
//! harness that inherits its login reads it from there).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;

use harnesses::spec::{HeadlessAuth, HeadlessSpec};
use harnesses::trial::Env;

/// Variables passed through from the app's environment unchanged.
pub const PASSED_THROUGH: [&str; 6] = ["LANG", "LC_ALL", "TERM", "TMPDIR", "USER", "LOGNAME"];

/// Where each isolated variable points.
#[derive(Clone, Copy, Debug)]
pub struct TrialPaths<'a> {
    /// The trial's temporary home.
    pub home: &'a Path,
    /// The harness's configuration root in the trial home.
    pub configuration: &'a Path,
    /// The stand-ins folder, first on `PATH`.
    pub stand_ins: &'a Path,
}

/// The child's whole environment, built from `env` (the app's environment). A later setting
/// of a name replaces an earlier one.
#[must_use]
pub fn child_environment(
    spec: &HeadlessSpec,
    paths: TrialPaths<'_>,
    env: Env<'_>,
) -> BTreeMap<OsString, OsString> {
    let mut environment = BTreeMap::new();
    let mut path = OsString::from(paths.stand_ins.as_os_str());
    if let Some(inherited) = env("PATH").filter(|value| !value.is_empty()) {
        path.push(":");
        path.push(inherited);
    }
    environment.insert(OsString::from("PATH"), path);
    for name in PASSED_THROUGH.into_iter().chain(["HOME"]) {
        if let Some(value) = env(name) {
            environment.insert(OsString::from(name), value);
        }
    }
    for (name, place) in &spec.isolate_env {
        environment.insert(
            OsString::from(name),
            place
                .in_trial(paths.home, paths.configuration)
                .into_os_string(),
        );
    }
    if let HeadlessAuth::EnvKey { vars } = &spec.auth {
        for name in vars {
            if let Some(value) = env(name) {
                environment.insert(OsString::from(name), value);
            }
        }
    }
    environment
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;
    use harnesses::spec::{HeadlessTransport, IsolatedPath, PrintFormat, PromptPlacement};

    fn spec(isolate: &[(&str, IsolatedPath)], auth: HeadlessAuth) -> HeadlessSpec {
        HeadlessSpec {
            command: "codex".to_owned(),
            version_args: Vec::new(),
            transport: HeadlessTransport::Print {
                format: PrintFormat::CodexExecJsonl,
                prompt: PromptPlacement::Argument,
            },
            args: Vec::new(),
            model_args: Vec::new(),
            workspace_args: Vec::new(),
            model_catalog: None,
            effort_args: Vec::new(),
            effort_levels: Vec::new(),
            delivery_args: Vec::new(),
            budget_args: Vec::new(),
            turn_args: Vec::new(),
            sandbox: vec!["-s".to_owned(), "workspace-write".to_owned()],
            isolate_env: isolate
                .iter()
                .map(|(name, place)| ((*name).to_owned(), *place))
                .collect(),
            auth,
            min_version: None,
            subcommand: Vec::new(),
            login_errors: Vec::new(),
            model_errors: Vec::new(),
            limit_errors: Vec::new(),
            login_check_args: Vec::new(),
            helper_args: Vec::new(),
        }
    }

    fn app_environment(name: &str) -> Option<OsString> {
        match name {
            "PATH" => Some("/usr/bin".into()),
            "HOME" => Some("/Users/me".into()),
            "LANG" => Some("en_GB.UTF-8".into()),
            "OPENAI_API_KEY" => Some("sk-secret".into()),
            "AWS_SECRET_ACCESS_KEY" => Some("leak".into()),
            "CODEX_HOME" => Some("/Users/me/.codex".into()),
            _ => None,
        }
    }

    fn names(environment: &BTreeMap<OsString, OsString>) -> Vec<String> {
        environment
            .keys()
            .map(|name| name.to_string_lossy().into_owned())
            .collect()
    }

    fn value<'a>(environment: &'a BTreeMap<OsString, OsString>, name: &str) -> Option<&'a OsStr> {
        environment.get(OsStr::new(name)).map(OsString::as_os_str)
    }

    #[test]
    fn the_child_environment_holds_nothing_outside_the_allowlist() {
        let paths = TrialPaths {
            home: Path::new("/trial/home"),
            configuration: Path::new("/trial/home/.codex"),
            stand_ins: Path::new("/trial/bin"),
        };
        let environment = child_environment(
            &spec(
                &[
                    ("CODEX_HOME", IsolatedPath::Config),
                    ("HOME", IsolatedPath::Home),
                ],
                HeadlessAuth::LinkFile { files: Vec::new() },
            ),
            paths,
            &app_environment,
        );
        assert_eq!(names(&environment), ["CODEX_HOME", "HOME", "LANG", "PATH"]);
        assert_eq!(value(&environment, "HOME"), Some(OsStr::new("/trial/home")));
        assert_eq!(
            value(&environment, "CODEX_HOME"),
            Some(OsStr::new("/trial/home/.codex"))
        );
        assert_eq!(
            value(&environment, "PATH"),
            Some(OsStr::new("/trial/bin:/usr/bin"))
        );
    }

    #[test]
    fn an_inherited_login_keeps_home_and_an_env_key_passes_only_its_variables() {
        let paths = TrialPaths {
            home: Path::new("/trial/home"),
            configuration: Path::new("/trial/home/.claude"),
            stand_ins: Path::new("/trial/bin"),
        };
        let inherited = child_environment(
            &spec(&[], HeadlessAuth::Inherit {}),
            paths,
            &app_environment,
        );
        assert_eq!(value(&inherited, "HOME"), Some(OsStr::new("/Users/me")));
        assert_eq!(names(&inherited), ["HOME", "LANG", "PATH"]);

        let keyed = child_environment(
            &spec(
                &[
                    ("HOME", IsolatedPath::Home),
                    ("XDG_CONFIG_HOME", IsolatedPath::XdgConfig),
                ],
                HeadlessAuth::EnvKey {
                    vars: vec!["OPENAI_API_KEY".to_owned()],
                },
            ),
            paths,
            &app_environment,
        );
        assert_eq!(
            names(&keyed),
            ["HOME", "LANG", "OPENAI_API_KEY", "PATH", "XDG_CONFIG_HOME"]
        );
        assert_eq!(
            value(&keyed, "XDG_CONFIG_HOME"),
            Some(OsStr::new("/trial/home/.config"))
        );
    }
}
