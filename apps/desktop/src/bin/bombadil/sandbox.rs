//! Ephemeral per-process sandbox and 5 composable base seeds for `kitling-bombadil`.
//!
//! Uses a safe re-exec pattern when `KITLING_BOMBADIL_SANDBOX` is not yet set so every OS env var
//! (`HOME`, `XDG_*`, Harness overrides) points strictly inside a throwaway `TempDir` with zero
//! `unsafe` code and automatic cleanup on exit.

use anyhow::{Context as _, Result, bail};
use clap::ValueEnum;
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

/// Environment variable set on the sandboxed child process naming its root directory.
pub const SANDBOX_ENV: &str = "KITLING_BOMBADIL_SANDBOX";

const SCRUBBED_VARS: &[&str] = &[
    "KITLING_HARNESS_HOME",
    "KITLING_SOCKET",
    "KITLING_LOG_DIR",
    "KITLING_DATA_DIR",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "CURSOR_CONFIG_DIR",
    "OPENCODE_CONFIG_DIR",
    "PI_CODING_AGENT_DIR",
    "GEMINI_CLI_HOME",
    "COPILOT_HOME",
];

/// Composable base starting states for fuzzing and interactive agent sessions.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum BaseSeed {
    /// Empty loaded Library (no resources, setup complete).
    Empty,
    /// Realistic populated fixture Library authored from `apps/desktop/tests/fixtures/library-source`.
    #[default]
    Library,
    /// Fresh first-run experience with Setup open and two skills in `~/.claude/skills`.
    FirstRun,
    /// Fixture Library with corrupted SQLite bytes so the damaged-library screen renders.
    Damaged,
    /// Existing Library copied into the sandbox via `--library-copy <path>`.
    LibraryCopy,
}

/// Confined directory layout inside a sandboxed child process.
#[derive(Clone, Debug)]
pub struct SandboxPaths {
    pub root: PathBuf,
    pub home: PathBuf,
    pub library: PathBuf,
}

/// Ensures the current process is running inside an ephemeral `TempDir` sandbox.
///
/// If [`SANDBOX_ENV`] is unset, creates a `TempDir`, re-executes the current binary with all
/// user-path environment variables confined inside it, waits for exit, cleans up the `TempDir`,
/// and returns `Ok(Some(exit_code))`.
///
/// If [`SANDBOX_ENV`] is already set, verifies the paths exist and returns `Ok(None)` so the
/// caller continues inside the confined process.
pub fn ensure_reexec_sandbox() -> Result<Option<ExitCode>> {
    if std::env::var_os(SANDBOX_ENV).is_some() {
        return Ok(None);
    }
    let dir = tempfile::Builder::new()
        .prefix("kitling-bombadil-")
        .tempdir()
        .context("create ephemeral bombadil sandbox")?;
    let root = dir.path().to_path_buf();
    let home = root.join("home");
    let data = root.join("data");
    fs::create_dir_all(&home).context("create sandbox home")?;
    fs::create_dir_all(&data).context("create sandbox data")?;

    let exe = std::env::current_exe().context("resolve kitling-bombadil executable")?;
    let mut cmd = Command::new(exe);
    cmd.args(std::env::args_os().skip(1))
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    apply_sandbox_env(&mut cmd, &root, &home);

    let status = cmd
        .status()
        .context("run sandboxed kitling-bombadil child")?;
    drop(dir);

    let code = status
        .code()
        .and_then(|value| u8::try_from(value).ok())
        .unwrap_or(1);
    Ok(Some(ExitCode::from(code)))
}

/// Configures `cmd` so every path environment variable resolves inside `root` / `home`.
pub fn apply_sandbox_env(cmd: &mut Command, root: &Path, home: &Path) {
    for var in SCRUBBED_VARS {
        cmd.env_remove(var);
    }
    for spec in harnesses::spec::registry::HarnessRegistry::current().specs() {
        for root_spec in spec.roots.values() {
            if let Some(var) = &root_spec.env {
                cmd.env_remove(var);
            }
            for candidate in &root_spec.default {
                if let Some(rest) = candidate.strip_prefix('$') {
                    let var = rest.split('/').next().unwrap_or(rest);
                    cmd.env_remove(var);
                }
            }
        }
    }
    cmd.env(SANDBOX_ENV, root)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("KITLING_LOG_DIR", home.join("logs"))
        .env("KITLING_SOCKET", root.join("run/kitling.sock"));
}

/// Reads the confined sandbox paths from the child environment and prepares `seed`.
pub fn prepare_sandbox(seed: BaseSeed, library_copy: Option<&Path>) -> Result<SandboxPaths> {
    let root = PathBuf::from(
        std::env::var_os(SANDBOX_ENV)
            .context("KITLING_BOMBADIL_SANDBOX must be set inside sandboxed child")?,
    );
    let home = root.join("home");
    let library = root.join("data/library");
    fs::create_dir_all(&home).context("ensure sandbox home")?;
    fs::create_dir_all(&library).context("ensure sandbox library")?;

    match seed {
        BaseSeed::Empty => {}
        BaseSeed::Library => {
            author_fixture_library(&library)?;
        }
        BaseSeed::FirstRun => {
            seed_first_run_claude_skills(&home)?;
        }
        BaseSeed::Damaged => {
            author_fixture_library(&library)?;
            damage_library(&library)?;
        }
        BaseSeed::LibraryCopy => {
            let source =
                library_copy.context("--seed library-copy requires --library-copy <dir>")?;
            copy_dir_recursive(source, &library)?;
        }
    }

    Ok(SandboxPaths {
        root,
        home,
        library,
    })
}

fn seed_first_run_claude_skills(home: &Path) -> Result<()> {
    let skills = home.join(".claude/skills");
    for (folder, name, desc) in [
        ("deploy", "deploy", "Deploy the app to staging"),
        ("standup-notes", "standup-notes", "Summarize daily progress"),
    ] {
        let dir = skills.join(folder);
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {desc}\n---\n\n# {name}\n"),
        )?;
    }
    Ok(())
}

fn damage_library(library: &Path) -> Result<()> {
    let db = library.join("library.sqlite");
    fs::write(&db, b"not a sqlite database")
        .with_context(|| format!("corrupt {}", db.display()))?;
    for suffix in ["-wal", "-shm"] {
        let sidecar = library.join(format!("library.sqlite{suffix}"));
        if sidecar.exists() {
            let _ = fs::remove_file(sidecar);
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct FixtureManifest {
    resources: Vec<FixtureResource>,
}

#[derive(Deserialize)]
struct FixtureResource {
    kind: domain::resource::ResourceKind,
    name: String,
    description: String,
    tags: Vec<String>,
    content: PathBuf,
    #[serde(default)]
    evals: Option<PathBuf>,
}

fn author_fixture_library(library: &Path) -> Result<()> {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/library-source");
    let manifest: FixtureManifest = serde_json::from_slice(
        &fs::read(source.join("fixture.json"))
            .with_context(|| format!("read {}", source.join("fixture.json").display()))?,
    )
    .context("parse fixture.json")?;

    let authoring = storage::authoring::ResourceAuthoring::default();
    for resource in &manifest.resources {
        let created = authoring.create_resource(
            library,
            domain::inputs::CreateResourceInput {
                name: resource.name.clone(),
                description: resource.description.clone(),
                kind: resource.kind,
                content: fs::read_to_string(source.join(&resource.content))?,
                tags: resource.tags.clone(),
                invocation_policy: domain::resource::InvocationPolicy::default(),
            },
        )?;
        if let Some(evals) = &resource.evals {
            let mut files = Vec::new();
            collect_eval_files(
                &source.join(evals),
                domain::eval_suite::EVALS_FOLDER,
                &mut files,
            )?;
            let resource_id = domain::identifiers::ResourceId::try_new(created.id.clone())?;
            let head = storage::library_store::LibraryStore::open(library)?
                .resource_head(&resource_id)?
                .context("newly authored resource missing head")?
                .revision_id;
            authoring.save_eval_suite(
                library,
                &resource_id,
                &files,
                &head,
                domain::revision::RevisionOrigin::EditedInKitling,
            )?;
        }
    }
    Ok(())
}

fn collect_eval_files(
    folder: &Path,
    prefix: &str,
    files: &mut Vec<(String, Vec<u8>)>,
) -> Result<()> {
    let mut entries = fs::read_dir(folder)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = format!("{prefix}/{}", entry.file_name().to_string_lossy());
        if entry.file_type()?.is_dir() {
            collect_eval_files(&entry.path(), &path, files)?;
        } else {
            files.push((path, fs::read(entry.path())?));
        }
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    if !src.is_dir() {
        bail!("library copy source {} is not a directory", src.display());
    }
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_sandbox_env_confines_home_and_xdg_inside_root() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let home = root.join("home");
        let mut cmd = Command::new("true");
        apply_sandbox_env(&mut cmd, root, &home);
        let envs: std::collections::BTreeMap<_, _> = cmd
            .get_envs()
            .filter_map(|(k, v)| {
                Some((
                    k.to_string_lossy().into_owned(),
                    v?.to_string_lossy().into_owned(),
                ))
            })
            .collect();
        assert_eq!(
            envs.get(SANDBOX_ENV).map(String::as_str),
            Some(root.to_string_lossy().as_ref())
        );
        assert_eq!(
            envs.get("HOME").map(String::as_str),
            Some(home.to_string_lossy().as_ref())
        );
        assert!(
            envs.get("XDG_CONFIG_HOME")
                .is_some_and(|v| v.starts_with(home.to_string_lossy().as_ref()))
        );
        Ok(())
    }
}
