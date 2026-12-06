//! Helpers shared by the runtime's unit tests.

use std::path::PathBuf;

use harnesses::{configuration::HarnessConfiguration, inventory::HarnessEnvironment};
use storage::library_location::resolve_library_location;
use tempfile::TempDir;

use crate::library::LibraryRuntime;

pub type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

pub fn test_id<T>(value: impl Into<String>) -> T
where
    T: TryFrom<String, Error = domain::errors::ValidationError>,
{
    T::try_from(value.into()).unwrap_or_else(|error| panic!("invalid test identifier: {error}"))
}

/// A temp folder holding a Library (`library`) and a harness home (`home`) beside it.
pub struct TestLibrary {
    pub folder: TempDir,
    pub home: PathBuf,
    pub library: PathBuf,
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

    /// The `git` on `PATH`, or `None` with a skip message when it is missing or too old.
    pub fn real_git(test: &str) -> Option<PathBuf> {
        let found = std::env::split_paths(&search_path())
            .map(|directory| directory.join("git"))
            .find(|candidate| candidate.is_file());
        let Some(git) = found else {
            eprintln!("skipped {test}: git is not installed, and this test needs a real git");
            return None;
        };
        let version = Command::new(&git)
            .arg("--version")
            .output()
            .ok()
            .and_then(|output| GitVersion::parse(&String::from_utf8_lossy(&output.stdout)));
        if version.is_none_or(|version| version < MIN_GIT_VERSION) {
            eprintln!(
                "skipped {test}: this test needs git {MIN_GIT_VERSION} or later, found {version:?}"
            );
            return None;
        }
        Some(git)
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
