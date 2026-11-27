//! Machine and build provenance shared by performance artifacts and size reports.

use std::{env, fs, io, path::Path, process::Command as ProcessCommand};

use anyhow::{Context, Result};
use domain::digest::finalize_hex;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::commands::{EXIT_USAGE, failure};

/// The cache states a measured scenario may declare.
pub const CACHE_STATES: [&str; 4] = ["cold", "warm_fs", "warm_app", "incremental"];

/// Where and how an artifact was produced; the environment half is its comparison key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Provenance {
    pub commit: String,
    pub toolchain: String,
    pub gpui_revision: String,
    pub os: String,
    pub hardware: String,
    pub binary_profile: String,
    pub binary_digest: String,
    pub cache_state: String,
}

/// Records the current machine, toolchain, and GPUI revision for `binary_digest`.
///
/// `KITLING_PERF_PROFILE` names the measured binary's profile (`release` or `debug`; anything
/// else is `custom`); without it the profile is the one xtask itself was built with.
///
/// # Errors
///
/// Returns an error when the repository root cannot be located.
pub fn provenance(binary_digest: String, cache_state: &str) -> Result<Provenance> {
    let root = crate::support::fs::repo_root()?;
    Ok(Provenance {
        commit: command_output("git", &["rev-parse", "--short=12", "HEAD"]).unwrap_or_else(unknown),
        toolchain: command_output("rustc", &["-V"]).unwrap_or_else(unknown),
        gpui_revision: gpui_revision(&root),
        os: format!("{}-{}", env::consts::OS, env::consts::ARCH),
        hardware: command_output("sysctl", &["-n", "hw.model"])
            .or_else(|| command_output("uname", &["-m"]))
            .unwrap_or_else(unknown),
        binary_profile: match env::var("KITLING_PERF_PROFILE").as_deref() {
            Ok("release") => "release",
            Ok("debug") => "debug",
            Ok(_) => "custom",
            Err(_) if cfg!(debug_assertions) => "debug",
            Err(_) => "release",
        }
        .to_owned(),
        binary_digest,
        cache_state: cache_state.to_owned(),
    })
}

fn unknown() -> String {
    "unknown".to_owned()
}

/// The trimmed stdout of a successful command, or `None`.
pub fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let output = ProcessCommand::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!value.is_empty()).then_some(value)
}

/// `KITLING_GPUI_REVISION` when set; otherwise the locked `gpui-pre` version and the
/// gpui-component revision pinned in the root manifest. Both are patched from `patches/`, so
/// the pair names the upstream base, not the local patch contents.
pub fn gpui_revision(root: &Path) -> String {
    if let Ok(revision) = env::var("KITLING_GPUI_REVISION") {
        return revision;
    }
    let version = fs::read_to_string(root.join("Cargo.lock"))
        .ok()
        .and_then(|lock| locked_version(&lock, "gpui-pre"));
    let revision = fs::read_to_string(root.join("Cargo.toml"))
        .ok()
        .and_then(|manifest| pinned_revision(&manifest, "gpui-component"));
    match (version, revision) {
        (Some(version), Some(revision)) => {
            format!("gpui-pre-{version}+gpui-component-{revision}")
        }
        _ => unknown(),
    }
}

fn locked_version(lock: &str, name: &str) -> Option<String> {
    let name_line = format!("name = \"{name}\"");
    lock.split("[[package]]")
        .find(|package| package.lines().any(|line| line.trim() == name_line))?
        .lines()
        .find_map(|line| line.trim().strip_prefix("version = \"")?.strip_suffix('"'))
        .map(ToOwned::to_owned)
}

fn pinned_revision(manifest: &str, name: &str) -> Option<String> {
    let prefix = format!("{name} = ");
    manifest
        .lines()
        .filter(|line| line.starts_with(&prefix))
        .find_map(|line| line.split("rev = \"").nth(1)?.split('"').next())
        .map(ToOwned::to_owned)
}

/// The SHA-256 of a file's bytes, read as a stream.
///
/// # Errors
///
/// Returns an error when the file cannot be read.
pub fn digest_file(path: &Path) -> Result<String> {
    let context = || format!("could not read {} for provenance", path.display());
    let mut file = fs::File::open(path).with_context(context)?;
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher).with_context(context)?;
    Ok(finalize_hex(hasher))
}

/// Rejects a cache state outside [`CACHE_STATES`] as invalid usage.
///
/// # Errors
///
/// Returns an invalid-usage failure for any other value.
pub fn validate_cache_state(cache_state: &str) -> Result<()> {
    if CACHE_STATES.contains(&cache_state) {
        Ok(())
    } else {
        Err(failure(
            EXIT_USAGE,
            format!("unsupported cache state {cache_state}"),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{locked_version, pinned_revision};
    use crate::support::fs::repo_root;

    #[test]
    fn the_gpui_revision_comes_from_the_lock_and_root_manifest() -> anyhow::Result<()> {
        let root = repo_root()?;
        let lock = std::fs::read_to_string(root.join("Cargo.lock"))?;
        let manifest = std::fs::read_to_string(root.join("Cargo.toml"))?;
        assert!(locked_version(&lock, "gpui-pre").is_some_and(|version| !version.is_empty()));
        assert!(
            pinned_revision(&manifest, "gpui-component").is_some_and(|revision| {
                revision.len() == 40 && revision.chars().all(|c| c.is_ascii_hexdigit())
            })
        );
        Ok(())
    }
}
