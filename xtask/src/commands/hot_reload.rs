//! `cargo xtask hot-reload`: runs a debug build of the desktop app under Dioxus's `dx`, which
//! patches edited view code into the running process (`docs/development.md`, "Hot reload").
//!
//! The app runs on a throwaway `HOME` and Library. Its environment is built from an allowlist, so
//! no inherited variable can point it at the real Library or Harness folders.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

use super::{EXIT_TOOL_UNAVAILABLE, failure, verify};
use crate::support::fs::repo_root;

/// 0.7.10 can't relaunch an unchanged build: it doesn't know Cargo's current build directory
/// layout, so it never recaptures the linker arguments.
const DX_VERSION: &str = "0.7.12";

/// `dx` builds with its own profile and compiler flags, so sharing `target/` would save nothing,
/// and a folder of its own can be deleted to get the space back.
const TARGET_DIR: &str = "target/hot-reload";

/// The first build writes about 4.5 GB.
const COLD_BUILD_MIN_FREE_BYTES: u64 = 10 * 1024 * 1024 * 1024;

const INHERITED: &[&str] = &[
    "COLORTERM",
    "DEVELOPER_DIR",
    "LANG",
    "LOGNAME",
    "PATH",
    "SDKROOT",
    "TERM",
    "TMPDIR",
    "USER",
];

/// Dependencies need no debug info here; leaving it out keeps the build small.
const CARGO_CONFIG: &str = "[profile.dev.package.\"*\"]\ndebug = 0\n";

#[derive(Debug, clap::Args)]
pub struct Options {
    /// Start with an empty Library instead of a copy of the fixture Library.
    #[arg(long)]
    empty: bool,
}

pub fn run(options: &Options) -> Result<()> {
    let root = repo_root()?;
    require_dx()?;
    let target = root.join(TARGET_DIR);
    if !target.is_dir() {
        let free = gpui_verify_xtask::free_bytes(&target)?;
        anyhow::ensure!(
            free >= COLD_BUILD_MIN_FREE_BYTES,
            "the first hot-reload build writes about 4.5 GB and needs 10 GiB free; {} GiB are",
            free / (1024 * 1024 * 1024)
        );
    }

    // Canonical, because the app compares paths; the short prefix keeps the socket path under
    // macOS's 104-byte limit.
    let temp = std::env::temp_dir()
        .canonicalize()
        .context("could not resolve the temporary folder")?;
    let sandbox = tempfile::Builder::new()
        .prefix("kitling-hot-")
        .tempdir_in(temp)
        .context("could not create the sandbox")?;
    let library = sandbox.path().join("library");
    install_harness_stubs(&sandbox.path().join("home").join(".local/bin"))
        .context("could not create the sandbox home")?;
    if options.empty {
        fs::create_dir(&library).context("could not create the empty Library")?;
    } else {
        verify::prepare_library(&root, &library)?;
    }
    let config = sandbox.path().join("cargo.toml");
    fs::write(&config, CARGO_CONFIG).context("could not write the Cargo settings")?;

    remove_old_archives(&target)?;

    let mut command = Command::new("dx");
    isolate(&mut command, sandbox.path())?;
    let status = command
        .args([
            "serve",
            "--hot-patch",
            "--macos",
            "--package=kitling",
            "--bin=kitling-desktop",
            "--features=hot-reload",
        ])
        .arg(format!(
            "--cargo-args=--locked --config {}",
            config.display()
        ))
        .arg(format!("--args=--data-dir {}", library.display()))
        .env("CARGO_TARGET_DIR", target)
        .env("DX_TELEMETRY_ENABLED", "false")
        // `dx` wraps rustc itself to capture its arguments.
        .env("RUSTC_WRAPPER", "")
        // The app's default filter hides GPUI's records, including a patch that failed to apply.
        .env(
            "RUST_LOG",
            std::env::var_os("RUST_LOG").unwrap_or_else(|| "info".into()),
        )
        .current_dir(&root)
        .status()
        .context("could not run dx")?;
    anyhow::ensure!(status.success(), "dx exited with {status}");
    Ok(())
}

/// Commands that do nothing, so the app has harnesses to show: under a harness home it finds one
/// only by its command inside that home.
fn install_harness_stubs(bin: &Path) -> std::io::Result<()> {
    fs::create_dir_all(bin)?;
    for name in ["claude", "codex"] {
        let stub = bin.join(name);
        fs::write(&stub, "#!/bin/sh\nexit 1\n")?;
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

/// Each `dx` launch writes a new 428 MB archive of the app's dependencies and never removes the
/// previous one.
fn remove_old_archives(target: &Path) -> Result<()> {
    let build = target.join("aarch64-apple-darwin/desktop-dev");
    let entries = match fs::read_dir(&build) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        entries => entries.with_context(|| format!("could not read {}", build.display()))?,
    };
    for entry in entries {
        let path = entry?.path();
        let is_archive = path.extension().is_some_and(|extension| extension == "a")
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("libdeps-"));
        if is_archive {
            fs::remove_file(&path)
                .with_context(|| format!("could not remove {}", path.display()))?;
        }
    }
    Ok(())
}

fn require_dx() -> Result<()> {
    let installed = Command::new("dx")
        .arg("--version")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| dx_version(&String::from_utf8_lossy(&output.stdout)));
    if installed.as_deref() == Some(DX_VERSION) {
        return Ok(());
    }
    Err(failure(
        EXIT_TOOL_UNAVAILABLE,
        format!(
            "hot reload needs dx {DX_VERSION} (found {}): `cargo install dioxus-cli --version \
             {DX_VERSION} --locked`",
            installed.as_deref().unwrap_or("none")
        ),
    ))
}

/// `dx --version` prints `dioxus 0.7.12 (57d6794)`.
fn dx_version(output: &str) -> Option<String> {
    output.split_whitespace().nth(1).map(str::to_owned)
}

/// Clears the environment down to [`INHERITED`] and points every place Kitling reads into
/// `sandbox`. The toolchain homes default to `$HOME`, so they are pinned to the real ones.
fn isolate(command: &mut Command, sandbox: &Path) -> Result<()> {
    command.env_clear();
    for name in INHERITED {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    let home = sandbox.join("home");
    command
        .env("CARGO_HOME", toolchain_home("CARGO_HOME", ".cargo")?)
        .env("RUSTUP_HOME", toolchain_home("RUSTUP_HOME", ".rustup")?)
        // `HOME` alone isn't enough: without this the app uses the real Trash and reads the
        // harnesses' system-wide settings.
        .env("KITLING_HARNESS_HOME", &home)
        .env("KITLING_LOG_DIR", home.join("logs"))
        .env(
            runtime::ipc::SOCKET_ENV,
            sandbox.join("run").join("kitling.sock"),
        )
        .env("HOME", home);
    Ok(())
}

fn toolchain_home(variable: &str, default: &str) -> Result<OsString> {
    if let Some(value) = std::env::var_os(variable) {
        return Ok(value);
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(default).into_os_string())
}

#[cfg(test)]
mod tests {
    use super::{INHERITED, dx_version, isolate};
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::process::Command;

    #[test]
    fn the_app_sees_only_the_allowlist_and_places_in_the_sandbox() -> anyhow::Result<()> {
        let mut command = Command::new("/usr/bin/env");
        // As if inherited from the shell: they would reach the real `~/.claude`.
        command
            .env("KITLING_HARNESS_HOME", "/Users/someone")
            .env("CLAUDE_CONFIG_DIR", "/Users/someone/.claude");
        isolate(&mut command, Path::new("/sandbox"))?;
        let output = String::from_utf8(command.output()?.stdout)?;
        let mut seen: BTreeMap<&str, &str> = output
            .lines()
            .filter_map(|line| line.split_once('='))
            .collect();
        for name in INHERITED.iter().chain(&["CARGO_HOME", "RUSTUP_HOME"]) {
            seen.remove(name);
        }
        assert_eq!(
            seen,
            BTreeMap::from([
                ("HOME", "/sandbox/home"),
                ("KITLING_HARNESS_HOME", "/sandbox/home"),
                ("KITLING_LOG_DIR", "/sandbox/home/logs"),
                ("KITLING_SOCKET", "/sandbox/run/kitling.sock"),
            ])
        );
        Ok(())
    }

    #[test]
    fn reads_the_dx_version() {
        assert_eq!(
            dx_version("dioxus 0.7.12 (57d6794)\n").as_deref(),
            Some("0.7.12")
        );
        assert_eq!(dx_version(""), None);
    }
}
