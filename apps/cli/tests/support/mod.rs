//! Isolation for integration tests that spawn `kitling`.
//!
//! Every child process gets a temporary HOME, Harness home, config home, and socket, so no test
//! can read or write the real user's Kitling settings or Harness folders.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

/// A temporary HOME with an empty Library beside it.
pub struct IsolatedHome {
    root: tempfile::TempDir,
}

impl IsolatedHome {
    pub fn new() -> std::io::Result<Self> {
        let root = tempfile::tempdir()?;
        std::fs::create_dir_all(root.path().join("home"))?;
        std::fs::create_dir_all(root.path().join("library"))?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        self.root.path()
    }

    pub fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    pub fn library(&self) -> PathBuf {
        self.root.path().join("library")
    }

    pub fn socket(&self) -> PathBuf {
        self.root.path().join("run").join("k.sock")
    }

    /// `kitling` with every environment input that locates user state pointed inside this
    /// temporary root, and no inherited actor.
    pub fn kitling(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kitling"));
        command
            .env("HOME", self.home())
            .env("KITLING_HARNESS_HOME", self.home())
            .env("XDG_CONFIG_HOME", self.home().join(".config"))
            .env("KITLING_SOCKET", self.socket())
            .env_remove("KITLING_ACTOR");
        command
    }
}
