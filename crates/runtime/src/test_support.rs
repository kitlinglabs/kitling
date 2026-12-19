//! Helpers shared by the runtime's unit tests.

use std::path::{Path, PathBuf};

use harnesses::configuration::HarnessConfiguration;
use harnesses::inventory::{HarnessEnvironment, detect_commands};
use storage::library_location::resolve_library_location;
use tempfile::TempDir;

use crate::library::LibraryRuntime;

pub type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// A temp folder holding a Library (`library`) and a harness home (`home`) beside it.
pub struct TestLibrary {
    pub folder: TempDir,
    pub home: PathBuf,
    pub library: PathBuf,
}

/// Installs stub executables under `home/.local/bin` for the `[detect]` commands of the
/// harness whose primary config directory is `harness_dir`, so strict install detection
/// recognizes it in hermetic tests.
pub fn install_test_harness_stub(home: &Path, harness_dir: &str) -> TestResult {
    let root = home.join(harness_dir.trim_matches('/'));
    for (configuration, commands) in detect_commands(&HarnessEnvironment::for_home(home)) {
        if configuration == root {
            install_command_stubs(home, commands)?;
        }
    }
    Ok(())
}

/// Installs stub executables under `home/.local/bin` for every harness whose primary config
/// directory already exists under `home`.
pub fn install_test_harness_stubs_for_home(home: &Path) -> TestResult {
    for (configuration, commands) in detect_commands(&HarnessEnvironment::for_home(home)) {
        if configuration.is_dir() {
            install_command_stubs(home, commands)?;
        }
    }
    Ok(())
}

/// Keep the returned dispatcher alive while capturing traces. With a single live dispatcher,
/// tracing-core computes a new callsite's interest from the registering thread's default, so a
/// callsite first hit by a concurrent test without a subscriber stays disabled.
#[must_use]
pub fn keep_callsite_interest_per_thread() -> tracing::Dispatch {
    tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default())
}

fn install_command_stubs(home: &Path, commands: &[String]) -> TestResult {
    let bin = home.join(".local/bin");
    std::fs::create_dir_all(&bin)?;
    for command in commands {
        let stub = bin.join(command);
        std::fs::write(&stub, "#!/bin/sh\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}

/// Opens a Library in a fresh temp folder, with the harness folders `harness_dirs` (such as
/// `.claude`) set up under its home.
pub fn test_library(
    configuration: HarnessConfiguration,
    harness_dirs: &[&str],
) -> TestResult<(TestLibrary, LibraryRuntime)> {
    let folder = tempfile::tempdir()?;
    let library = folder.path().join("library");
    let home = folder.path().join("home");
    std::fs::create_dir_all(&library)?;
    std::fs::create_dir_all(&home)?;
    for harness_dir in harness_dirs {
        std::fs::create_dir_all(home.join(harness_dir))?;
        install_test_harness_stub(&home, harness_dir)?;
    }
    let runtime = LibraryRuntime::open(
        resolve_library_location(&library)?,
        configuration,
        HarnessEnvironment::for_home(&home),
    )?;
    Ok((
        TestLibrary {
            folder,
            home,
            library,
        },
        runtime,
    ))
}

/// A configuration with Claude Code as the only enabled harness.
pub fn claude_code_only() -> HarnessConfiguration {
    let configuration = HarnessConfiguration::default();
    configuration.replace(true, [domain::harness::HarnessId::ClaudeCode]);
    configuration
}

pub mod git {
    //! A real `git` for fixture repositories, run without the user's configuration.

    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use crate::git::{GitVersion, MIN_GIT_VERSION};

    pub fn search_path() -> OsString {
        std::env::var_os("PATH").unwrap_or_default()
    }

    /// Set to `1` to let a test that needs a real `git` pass without running when `git` is
    /// missing or too old. Without it such a test fails, so CI never passes untested.
    pub const ALLOW_MISSING_GIT: &str = "KITLING_TESTS_ALLOW_MISSING_GIT";

    /// The `git` on `PATH`. When it is missing or too old the test fails, unless
    /// [`ALLOW_MISSING_GIT`] is `1`: then this is `None` with a skip message.
    pub fn real_git(test: &str) -> Option<PathBuf> {
        let found = std::env::split_paths(&search_path())
            .map(|directory| directory.join("git"))
            .find(|candidate| candidate.is_file());
        let Some(git) = found else {
            return missing(test, "git is not installed, and this test needs a real git");
        };
        let version = Command::new(&git)
            .arg("--version")
            .output()
            .ok()
            .and_then(|output| GitVersion::parse(&String::from_utf8_lossy(&output.stdout)));
        if version.is_none_or(|version| version < MIN_GIT_VERSION) {
            return missing(
                test,
                &format!("this test needs git {MIN_GIT_VERSION} or later, found {version:?}"),
            );
        }
        Some(git)
    }

    fn missing(test: &str, reason: &str) -> Option<PathBuf> {
        if std::env::var_os(ALLOW_MISSING_GIT).is_some_and(|allowed| allowed == "1") {
            eprintln!("skipped {test}: {reason}");
            return None;
        }
        panic!("{test}: {reason}; set {ALLOW_MISSING_GIT}=1 to skip tests that need git");
    }

    /// `git` with a cleared environment: only `PATH`, `home` as `HOME`, no system
    /// configuration, the C locale and a fixed author and committer.
    pub fn hermetic_git(git: &Path, home: &Path) -> Command {
        let mut command = Command::new(git);
        command
            .env_clear()
            .env("PATH", search_path())
            .env("HOME", home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("LANG", "C")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid");
        command
    }
}
