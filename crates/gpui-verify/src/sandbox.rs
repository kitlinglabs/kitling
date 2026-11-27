//! The sandbox guard: the runner starts only inside a directory made for it, and fails closed.

use crate::cli::SandboxPaths;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// What the guard checks, set by the app ([`crate::app::VerifyApp::sandbox_policy`]).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SandboxPolicy {
    /// The environment variable naming the sandbox directory, such as `MY_APP_VERIFY_SANDBOX`.
    /// The orchestrator sets it; a person running the binary by hand does not.
    pub env_var: &'static str,
    /// The marker file whose presence says a directory was made to be a verify sandbox.
    pub marker: &'static str,
    /// Every variable besides `HOME` whose value names a place the app (or anything it
    /// launches) reads or writes: each must be unset or name a place inside the sandbox.
    pub path_variables: BTreeSet<String>,
}

/// Why the runner refused to start. Every one exits with the usage code.
#[derive(Debug, thiserror::Error)]
pub enum SandboxRefusal {
    #[error("{0} is not set")]
    EnvMissing(&'static str),
    #[error("HOME is not set")]
    HomeMissing,
    #[error("{what} {path:?} cannot be resolved: {source}")]
    Unresolvable {
        what: &'static str,
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("--sandbox {flag:?} is not the {env_var} directory {env:?}")]
    Mismatch {
        env_var: &'static str,
        env: PathBuf,
        flag: PathBuf,
    },
    #[error("{dir:?} has no {marker} marker")]
    MarkerMissing { dir: PathBuf, marker: &'static str },
    #[error("{what} {path:?} is not inside the sandbox {sandbox:?}")]
    Outside {
        what: &'static str,
        path: PathBuf,
        sandbox: PathBuf,
    },
    #[error(
        "{name}={value:?} is not an absolute path; unset it or set it to a folder inside the \
         sandbox {sandbox:?}"
    )]
    VariableNotAbsolute {
        name: String,
        value: PathBuf,
        sandbox: PathBuf,
    },
    #[error("{name}={path:?} cannot be resolved: {source}")]
    VariableUnresolvable {
        name: String,
        path: PathBuf,
        source: std::io::Error,
    },
    #[error(
        "{name}={path:?} is not inside the sandbox {sandbox:?}; unset it or set it to a folder \
         inside"
    )]
    VariableOutside {
        name: String,
        path: PathBuf,
        sandbox: PathBuf,
    },
}

/// Resolved, checked sandbox paths. Every path is canonical and inside `root`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Sandbox {
    pub root: PathBuf,
    /// The resolved `HOME`.
    pub home: PathBuf,
    pub data_dir: PathBuf,
    pub out: PathBuf,
}

/// Admits a run only inside a directory made for it.
///
/// The policy's `env_var` must name the `--sandbox` directory, that directory must hold the
/// policy's `marker`, `HOME`, `--data-dir`, and `--out` must all resolve inside it, and every
/// policy path variable must be unset or name a place inside it. Symlinks are resolved first,
/// so none can lead out. `env` reads one variable of the process environment.
///
/// # Errors
///
/// Returns the first [`SandboxRefusal`] found.
pub fn admit(
    env: impl Fn(&str) -> Option<OsString>,
    paths: &SandboxPaths,
    policy: &SandboxPolicy,
) -> Result<Sandbox, SandboxRefusal> {
    let sandbox_env = env(policy.env_var)
        .filter(|value| !value.is_empty())
        .ok_or(SandboxRefusal::EnvMissing(policy.env_var))?;
    let root = resolve(policy.env_var, Path::new(&sandbox_env))?;
    let flag = resolve("--sandbox", &paths.sandbox)?;
    if flag != root {
        return Err(SandboxRefusal::Mismatch {
            env_var: policy.env_var,
            env: root,
            flag,
        });
    }
    if !root.join(policy.marker).is_file() {
        return Err(SandboxRefusal::MarkerMissing {
            dir: root,
            marker: policy.marker,
        });
    }
    let home = env("HOME")
        .filter(|value| !value.is_empty())
        .ok_or(SandboxRefusal::HomeMissing)?;
    let home = inside(&root, "HOME", Path::new(&home))?;
    let data_dir = inside(&root, "--data-dir", &paths.data_dir)?;
    let out = inside(&root, "--out", &paths.out)?;
    for name in &policy.path_variables {
        if let Some(value) = env(name) {
            variable_inside(&root, name.clone(), PathBuf::from(value))?;
        }
    }
    Ok(Sandbox {
        root,
        home,
        data_dir,
        out,
    })
}

/// Checks that the variable `name`, set to `value`, names a place inside `root`. The place
/// need not exist yet (an agent's folder is created on first use), so the deepest folder of it
/// that exists is resolved and the rest, which must not climb with `..`, is joined to it. Every
/// set value counts, even an empty one: some readers would use it as a relative path.
fn variable_inside(root: &Path, name: String, value: PathBuf) -> Result<(), SandboxRefusal> {
    if !value.is_absolute() {
        return Err(SandboxRefusal::VariableNotAbsolute {
            name,
            value,
            sandbox: root.to_path_buf(),
        });
    }
    let mut existing = value.as_path();
    let mut missing = Vec::new();
    // Not following links: a dangling one fails to resolve below instead of counting as missing.
    while existing.symlink_metadata().is_err() {
        let (Some(parent), Some(last)) = (existing.parent(), existing.components().next_back())
        else {
            break;
        };
        missing.push(last);
        existing = parent;
    }
    let resolved =
        existing
            .canonicalize()
            .map_err(|source| SandboxRefusal::VariableUnresolvable {
                name: name.clone(),
                path: value.clone(),
                source,
            })?;
    let climbs = missing
        .iter()
        .any(|component| !matches!(component, Component::Normal(_)));
    let path = missing
        .iter()
        .rev()
        .fold(resolved, |path, component| path.join(component));
    if climbs || !path.starts_with(root) {
        return Err(SandboxRefusal::VariableOutside {
            name,
            path,
            sandbox: root.to_path_buf(),
        });
    }
    Ok(())
}

fn resolve(what: &'static str, path: &Path) -> Result<PathBuf, SandboxRefusal> {
    path.canonicalize()
        .map_err(|source| SandboxRefusal::Unresolvable {
            what,
            path: path.to_path_buf(),
            source,
        })
}

fn inside(root: &Path, what: &'static str, path: &Path) -> Result<PathBuf, SandboxRefusal> {
    let resolved = resolve(what, path)?;
    if resolved.starts_with(root) {
        Ok(resolved)
    } else {
        Err(SandboxRefusal::Outside {
            what,
            path: resolved,
            sandbox: root.to_path_buf(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const ENV_VAR: &str = "APP_VERIFY_SANDBOX";
    const MARKER: &str = ".app-verify-sandbox";
    const VARIABLES: [&str; 4] = [
        "APP_HOME",
        "APP_SOCKET",
        "AGENT_CONFIG_DIR",
        "XDG_CONFIG_HOME",
    ];

    fn policy() -> SandboxPolicy {
        SandboxPolicy {
            env_var: ENV_VAR,
            marker: MARKER,
            path_variables: VARIABLES.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    fn admit(
        env: impl Fn(&str) -> Option<OsString>,
        paths: &SandboxPaths,
    ) -> Result<Sandbox, SandboxRefusal> {
        super::admit(env, paths, &policy())
    }

    struct Fixture {
        root: tempfile::TempDir,
    }

    /// A process environment: the sandbox variable, `HOME`, and any other variables.
    #[derive(Clone, Default)]
    struct Env(HashMap<String, OsString>);

    impl Env {
        fn with(mut self, name: &str, value: Option<OsString>) -> Self {
            match value {
                Some(value) => self.0.insert(name.to_owned(), value),
                None => self.0.remove(name),
            };
            self
        }

        fn lookup(&self) -> impl Fn(&str) -> Option<OsString> + '_ {
            |name| self.0.get(name).cloned()
        }
    }

    impl Fixture {
        fn new() -> std::io::Result<Self> {
            let root = tempfile::tempdir()?;
            for dir in ["home", "library", "out"] {
                std::fs::create_dir(root.path().join(dir))?;
            }
            std::fs::write(root.path().join(MARKER), "")?;
            Ok(Self { root })
        }

        fn path(&self, child: &str) -> PathBuf {
            self.root.path().join(child)
        }

        fn paths(&self) -> SandboxPaths {
            SandboxPaths {
                sandbox: self.root.path().to_path_buf(),
                data_dir: self.path("library"),
                out: self.path("out"),
            }
        }

        fn sandbox_env(&self) -> OsString {
            OsString::from(self.root.path())
        }

        fn home(&self) -> OsString {
            OsString::from(self.path("home"))
        }

        /// The environment the orchestrator gives the runner.
        fn env(&self) -> Env {
            Env::default()
                .with(ENV_VAR, Some(self.sandbox_env()))
                .with("HOME", Some(self.home()))
        }
    }

    #[test]
    fn a_marked_sandbox_holding_every_path_is_admitted() -> std::io::Result<()> {
        let fixture = Fixture::new()?;
        let env = fixture.env();
        let sandbox = admit(env.lookup(), &fixture.paths())
            .unwrap_or_else(|refusal| panic!("refused: {refusal}"));
        let root = fixture.root.path().canonicalize()?;
        assert_eq!(sandbox.data_dir, root.join("library"));
        assert_eq!(sandbox.out, root.join("out"));
        assert_eq!(sandbox.home, root.join("home"));
        assert_eq!(sandbox.root, root);
        Ok(())
    }

    #[test]
    fn every_unsafe_setup_is_refused() -> std::io::Result<()> {
        let fixture = Fixture::new()?;
        let elsewhere = tempfile::tempdir()?;
        let outside = || Some(OsString::from(elsewhere.path()));

        let refusal = |env: Env, paths: SandboxPaths| admit(env.lookup(), &paths).err();

        assert!(matches!(
            refusal(fixture.env().with(ENV_VAR, None), fixture.paths()),
            Some(SandboxRefusal::EnvMissing(_))
        ));
        assert!(matches!(
            refusal(
                fixture.env().with(ENV_VAR, Some(OsString::new())),
                fixture.paths()
            ),
            Some(SandboxRefusal::EnvMissing(_))
        ));
        assert!(matches!(
            refusal(fixture.env().with(ENV_VAR, outside()), fixture.paths()),
            Some(SandboxRefusal::Mismatch { .. })
        ));
        assert!(matches!(
            refusal(fixture.env().with("HOME", None), fixture.paths()),
            Some(SandboxRefusal::HomeMissing)
        ));
        // The real home, or any other folder, is outside.
        assert!(matches!(
            refusal(fixture.env().with("HOME", outside()), fixture.paths()),
            Some(SandboxRefusal::Outside { what: "HOME", .. })
        ));
        let mut paths = fixture.paths();
        paths.data_dir = elsewhere.path().to_path_buf();
        assert!(matches!(
            refusal(fixture.env(), paths),
            Some(SandboxRefusal::Outside {
                what: "--data-dir",
                ..
            })
        ));
        // `..` cannot climb out once resolved.
        let mut paths = fixture.paths();
        paths.out = fixture.path("out/../..");
        assert!(matches!(
            refusal(fixture.env(), paths),
            Some(SandboxRefusal::Outside { what: "--out", .. })
        ));
        let mut paths = fixture.paths();
        paths.data_dir = fixture.path("missing");
        assert!(matches!(
            refusal(fixture.env(), paths),
            Some(SandboxRefusal::Unresolvable { .. })
        ));

        std::fs::remove_file(fixture.path(MARKER))?;
        assert!(matches!(
            refusal(fixture.env(), fixture.paths()),
            Some(SandboxRefusal::MarkerMissing { .. })
        ));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_sandbox_is_refused() -> std::io::Result<()> {
        let fixture = Fixture::new()?;
        let elsewhere = tempfile::tempdir()?;
        std::os::unix::fs::symlink(elsewhere.path(), fixture.path("link"))?;
        let mut paths = fixture.paths();
        paths.data_dir = fixture.path("link");
        let env = fixture.env();
        assert!(matches!(
            admit(env.lookup(), &paths),
            Err(SandboxRefusal::Outside {
                what: "--data-dir",
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn a_path_variable_pointing_out_of_the_sandbox_is_refused() -> std::io::Result<()> {
        let fixture = Fixture::new()?;
        let elsewhere = tempfile::tempdir()?;
        for name in policy().path_variables {
            let env = fixture
                .env()
                .with(&name, Some(OsString::from(elsewhere.path())));
            match admit(env.lookup(), &fixture.paths()) {
                Err(SandboxRefusal::VariableOutside { name: refused, .. }) => {
                    assert_eq!(refused, name);
                }
                other => panic!("{name} outside the sandbox: {other:?}"),
            }
        }
        // A folder that does not exist yet, below one outside.
        let env = fixture.env().with(
            "APP_HOME",
            Some(OsString::from(elsewhere.path().join("not/yet"))),
        );
        assert!(matches!(
            admit(env.lookup(), &fixture.paths()),
            Err(SandboxRefusal::VariableOutside { .. })
        ));
        // A missing tail that climbs out.
        let env = fixture.env().with(
            "AGENT_CONFIG_DIR",
            Some(OsString::from(fixture.path("home/missing/../../.."))),
        );
        assert!(matches!(
            admit(env.lookup(), &fixture.paths()),
            Err(SandboxRefusal::VariableOutside { .. })
        ));
        // Relative and empty values resolve against wherever the process runs.
        for value in ["relative/dir", ""] {
            let env = fixture
                .env()
                .with("AGENT_CONFIG_DIR", Some(OsString::from(value)));
            assert!(
                matches!(
                    admit(env.lookup(), &fixture.paths()),
                    Err(SandboxRefusal::VariableNotAbsolute { .. })
                ),
                "{value:?}"
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_path_variable_through_a_dangling_symlink_is_refused() -> std::io::Result<()> {
        let fixture = Fixture::new()?;
        std::os::unix::fs::symlink("/nonexistent/app-elsewhere", fixture.path("dangling"))?;
        let env = fixture
            .env()
            .with("APP_SOCKET", Some(OsString::from(fixture.path("dangling"))));
        assert!(matches!(
            admit(env.lookup(), &fixture.paths()),
            Err(SandboxRefusal::VariableUnresolvable { .. })
        ));
        Ok(())
    }

    #[test]
    fn path_variables_inside_the_sandbox_are_admitted() -> std::io::Result<()> {
        let fixture = Fixture::new()?;
        let env = fixture
            .env()
            .with("APP_HOME", Some(OsString::from(fixture.path("home"))))
            // Created on first use, so it need not exist yet.
            .with(
                "AGENT_CONFIG_DIR",
                Some(OsString::from(fixture.path("home/.claude"))),
            )
            .with(
                "XDG_CONFIG_HOME",
                Some(OsString::from(fixture.path("home/.config"))),
            );
        assert!(admit(env.lookup(), &fixture.paths()).is_ok());
        Ok(())
    }
}
