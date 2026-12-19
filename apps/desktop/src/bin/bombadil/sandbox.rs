//! The fail-closed sandbox and the base seeds of `kitling-bombadil`.
//!
//! The child [`admit`]s itself, with the same check `kitling-desktop verify` runs, before it
//! reads, writes, or deletes anything there.

use crate::seeds::{self, path_variables};
use anyhow::{Context as _, Result, bail};
use clap::ValueEnum;
use gpui_verify::sandbox::{SandboxPolicy, SandboxRefusal};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use storage::library_copy::Rewrite;
use storage::library_store::LibraryStore;

pub const SANDBOX_ENV: &str = "KITLING_BOMBADIL_SANDBOX";

/// [`admit`] refuses a root without it.
const MARKER: &str = ".kitling-bombadil-sandbox";

const HOME_DIR: &str = "home";

const LIBRARY_DIR: &str = "data/library";

const FIXTURE_LIBRARY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/library");

/// Composable base starting states for fuzzing and interactive agent sessions.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum BaseSeed {
    /// Empty loaded Library (no resources, setup complete).
    Empty,
    /// The generated fixture Library `apps/desktop/tests/fixtures/library`, as verify's
    /// `library` fixture (generate it with `cargo xtask fixtures`).
    #[default]
    Library,
    /// Fresh first-run experience with Setup open and two skills in `~/.claude/skills`.
    FirstRun,
    /// The fixture Library with its database damaged, so the damaged-Library screen renders.
    Damaged,
    /// A copy of an existing Library (`--library-copy <path>`): its database snapshotted, every
    /// path it names rewritten into the sandbox, and refused if any still names a place outside.
    LibraryCopy,
}

#[derive(Clone, Debug)]
pub struct SandboxPaths {
    pub root: PathBuf,
    pub home: PathBuf,
    pub library: PathBuf,
}

impl SandboxPaths {
    fn under(root: PathBuf) -> Self {
        Self {
            home: root.join(HOME_DIR),
            library: root.join(LIBRARY_DIR),
            root,
        }
    }
}

/// The folder is removed when the returned value drops, so a seed that fails leaves nothing to
/// mount.
pub fn create(
    prefix: &str,
    seed: BaseSeed,
    library_copy: Option<&Path>,
) -> Result<tempfile::TempDir> {
    let temp = std::env::temp_dir()
        .canonicalize()
        .context("resolve the temporary folder")?;
    let dir = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(temp)
        .context("create the sandbox")?;
    let paths = SandboxPaths::under(dir.path().to_path_buf());
    fs::create_dir_all(&paths.home).context("create the sandbox home")?;
    fs::create_dir_all(&paths.library).context("create the sandbox Library")?;
    match seed {
        BaseSeed::Empty => {}
        BaseSeed::Library => copy_fixture(&paths.library)?,
        BaseSeed::FirstRun => seed_first_run_claude_skills(&paths.home)?,
        BaseSeed::Damaged => {
            copy_fixture(&paths.library)?;
            seeds::damage_library(&paths.library).context("damage the fixture Library")?;
        }
        BaseSeed::LibraryCopy => {
            let source = library_copy.context("--seed library-copy needs --library-copy <dir>")?;
            copy_library(source, &real_home()?, &paths)?;
        }
    }
    fs::write(paths.root.join(MARKER), b"").context("mark the sandbox")?;
    Ok(dir)
}

/// `None` in the sandboxed child, which must then [`admit`] itself.
pub fn reexec_in_sandbox(seed: BaseSeed, library_copy: Option<&Path>) -> Result<Option<ExitCode>> {
    if std::env::var_os(SANDBOX_ENV).is_some() {
        return Ok(None);
    }
    let dir = create("kitling-bombadil-", seed, library_copy)?;
    let exe = std::env::current_exe().context("resolve kitling-bombadil executable")?;
    let mut cmd = Command::new(exe);
    cmd.args(std::env::args_os().skip(1))
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    apply_sandbox_env(&mut cmd, dir.path());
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

pub fn apply_sandbox_env(cmd: &mut Command, root: &Path) {
    for name in path_variables() {
        cmd.env_remove(name);
    }
    let home = root.join(HOME_DIR);
    cmd.env(SANDBOX_ENV, root)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("KITLING_LOG_DIR", home.join("logs"))
        .env(runtime::ipc::SOCKET_ENV, root.join("run/kitling.sock"))
        .env("HOME", home);
}

pub fn admit() -> Result<SandboxPaths, SandboxRefusal> {
    admit_with(|name| std::env::var_os(name))
}

fn admit_with(env: impl Fn(&str) -> Option<OsString>) -> Result<SandboxPaths, SandboxRefusal> {
    let root = env(SANDBOX_ENV).map_or_default(PathBuf::from);
    let library = root.join(LIBRARY_DIR);
    let admitted = gpui_verify::sandbox::admit(
        &env,
        &gpui_verify::cli::SandboxPaths {
            sandbox: root.clone(),
            data_dir: library,
            out: root,
        },
        &SandboxPolicy {
            env_var: SANDBOX_ENV,
            marker: MARKER,
            path_variables: path_variables(),
        },
    )?;
    Ok(SandboxPaths {
        root: admitted.root,
        home: admitted.home,
        library: admitted.data_dir,
    })
}

fn real_home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")?
        .canonicalize()
        .context("resolve HOME")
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

fn copy_fixture(library: &Path) -> Result<()> {
    let fixture = Path::new(FIXTURE_LIBRARY);
    if !LibraryStore::database_path(fixture).is_file() {
        bail!(
            "the fixture Library {} is missing; generate it with `cargo xtask fixtures`",
            fixture.display()
        );
    }
    storage::library_copy::copy_library(fixture, library)?;
    LibraryStore::open(library)
        .and_then(|mut store| store.validate_current_schema())
        .with_context(|| {
            format!(
                "the fixture Library {} is stale; regenerate it with `cargo xtask fixtures`",
                fixture.display()
            )
        })
}

/// As `kitling-desktop verify --library-copy` does: the copy is refused if, once rewritten, it
/// still names a place outside the sandbox.
fn copy_library(source: &Path, real_home: &Path, paths: &SandboxPaths) -> Result<()> {
    let source = source
        .canonicalize()
        .with_context(|| format!("read the Library at {}", source.display()))?;
    let database = LibraryStore::database_path(&source);
    if !database.is_file() {
        bail!("{} holds no Library database", source.display());
    }
    storage::library_copy::copy_library(&source, &paths.library)?;
    seeds::confine_copy(
        &paths.library,
        &paths.home,
        &paths.root,
        real_home,
        &Rewrite::new([
            (source, paths.library.clone()),
            (real_home.to_path_buf(), paths.home.clone()),
        ])?,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seeds::CopyRefused;
    use std::collections::HashMap;

    type ExpectedRefusal = fn(&SandboxRefusal) -> bool;

    fn child_env(root: &Path, inherited: &[(&str, &Path)]) -> HashMap<String, OsString> {
        let mut env: HashMap<String, OsString> = inherited
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.as_os_str().to_owned()))
            .collect();
        let mut cmd = Command::new("true");
        apply_sandbox_env(&mut cmd, root);
        for (name, value) in cmd.get_envs() {
            let name = name.to_string_lossy().into_owned();
            match value {
                Some(value) => env.insert(name, value.to_owned()),
                None => env.remove(&name),
            };
        }
        env
    }

    #[test]
    fn a_new_sandbox_admits_its_child_with_every_inherited_path_scrubbed() -> Result<()> {
        let sandbox = create("bombadil-test-", BaseSeed::Empty, None)?;
        let elsewhere = tempfile::tempdir()?;
        let env = child_env(
            sandbox.path(),
            &[
                ("HOME", elsewhere.path()),
                ("CLAUDE_CONFIG_DIR", elsewhere.path()),
                ("CODEX_HOME", elsewhere.path()),
                ("KITLING_HARNESS_HOME", elsewhere.path()),
            ],
        );
        let admitted = admit_with(|name| env.get(name).cloned())?;
        assert_eq!(admitted.root, sandbox.path());
        assert_eq!(admitted.home, sandbox.path().join(HOME_DIR));
        assert_eq!(admitted.library, sandbox.path().join(LIBRARY_DIR));
        Ok(())
    }

    #[test]
    fn an_unsafe_sandbox_is_refused() -> Result<()> {
        let sandbox = create("bombadil-test-", BaseSeed::Empty, None)?;
        let elsewhere = tempfile::tempdir()?;
        let unmarked = tempfile::tempdir()?;
        fs::create_dir_all(unmarked.path().join(HOME_DIR))?;
        fs::create_dir_all(unmarked.path().join(LIBRARY_DIR))?;
        let outside = || elsewhere.path().as_os_str().to_owned();
        let cases: [(&str, HashMap<String, OsString>, ExpectedRefusal); 4] = [
            (
                "a root without the marker",
                child_env(unmarked.path(), &[]),
                |refusal| matches!(refusal, SandboxRefusal::MarkerMissing { .. }),
            ),
            (
                "HOME outside the root",
                {
                    let mut env = child_env(sandbox.path(), &[]);
                    env.insert("HOME".to_owned(), outside());
                    env
                },
                |refusal| matches!(refusal, SandboxRefusal::Outside { what: "HOME", .. }),
            ),
            (
                "a path variable outside the root",
                {
                    let mut env = child_env(sandbox.path(), &[]);
                    env.insert("CLAUDE_CONFIG_DIR".to_owned(), outside());
                    env
                },
                |refusal| matches!(refusal, SandboxRefusal::VariableOutside { name, .. } if name == "CLAUDE_CONFIG_DIR"),
            ),
            (
                "no sandbox at all",
                {
                    let mut env = child_env(sandbox.path(), &[]);
                    env.remove(SANDBOX_ENV);
                    env
                },
                |refusal| matches!(refusal, SandboxRefusal::EnvMissing(SANDBOX_ENV)),
            ),
        ];
        for (case, env, expected) in cases {
            match admit_with(|name| env.get(name).cloned()) {
                Err(refusal) if expected(&refusal) => {}
                other => panic!("{case}: {:?}", other.map(|paths| paths.root)),
            }
        }
        Ok(())
    }

    fn real_library(real_home: &Path, harness_home: &Path) -> Result<PathBuf> {
        let library = real_home.join("Library");
        fs::create_dir_all(&library)?;
        LibraryStore::open(&library)?.record_harness_home(Some(harness_home))?;
        Ok(library)
    }

    fn empty_sandbox() -> Result<(tempfile::TempDir, SandboxPaths)> {
        let dir = tempfile::tempdir()?;
        let paths = SandboxPaths::under(dir.path().canonicalize()?);
        fs::create_dir_all(&paths.home)?;
        fs::create_dir_all(&paths.library)?;
        Ok((dir, paths))
    }

    #[test]
    fn a_library_copy_naming_the_real_home_is_pointed_into_the_sandbox() -> Result<()> {
        let real = tempfile::tempdir()?;
        let real_home = real.path().canonicalize()?;
        let source = real_library(&real_home, &real_home)?;
        let (_dir, paths) = empty_sandbox()?;
        copy_library(&source, &real_home, &paths)?;
        let nothing_left_to_rewrite = Rewrite::new([])?;
        seeds::confine_copy(
            &paths.library,
            &paths.home,
            &paths.root,
            &real_home,
            &nothing_left_to_rewrite,
        )?;
        Ok(())
    }

    #[test]
    fn a_library_copy_naming_a_place_outside_the_sandbox_is_refused() -> Result<()> {
        let real = tempfile::tempdir()?;
        let real_home = real.path().canonicalize()?;
        let source = real_library(&real_home, Path::new("/opt/elsewhere"))?;
        let (_dir, paths) = empty_sandbox()?;
        let error = copy_library(&source, &real_home, &paths)
            .err()
            .context("a copy naming /opt/elsewhere was accepted")?;
        match error.downcast_ref::<CopyRefused>() {
            Some(CopyRefused::Escapes { first, .. }) => {
                assert_eq!(first.path, "/opt/elsewhere");
            }
            other => panic!("refused for another reason: {other:?} ({error:#})"),
        }
        Ok(())
    }
}
