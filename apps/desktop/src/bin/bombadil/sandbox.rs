//! The fail-closed sandbox and the base seeds of `kitling-bombadil`.
//!
//! The launching process (`serve` before it runs itself again, `session start` before it spawns
//! the daemon) makes a fresh folder, seeds its home and Library, marks it, and starts the child
//! with every path variable unset or naming a place inside it ([`apply_sandbox_env`]). The child
//! admits itself with [`admit`], the check `kitling-desktop verify` runs (the marker, the
//! resolved root, `HOME` and every path variable inside it), before it reads, writes, or deletes
//! anything there.

use crate::seeds::{self, path_variables};
use anyhow::{Context as _, Result, bail};
use clap::ValueEnum;
use gpui_verify::sandbox::{SandboxPolicy, SandboxRefusal};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use storage::library_copy::{Rewrite, snapshot_database};
use storage::library_store::LibraryStore;

/// Environment variable naming the sandbox's root in the sandboxed child process.
pub const SANDBOX_ENV: &str = "KITLING_BOMBADIL_SANDBOX";

/// The file only a sandbox this program made and seeded holds: [`admit`] refuses a root without
/// it.
const MARKER: &str = ".kitling-bombadil-sandbox";

/// The sandbox's home, below its root.
const HOME_DIR: &str = "home";

/// The sandbox's Library, below its root.
const LIBRARY_DIR: &str = "data/library";

/// The generated fixture Library `kitling-desktop verify` copies for its `library` seed.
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

/// The confined layout of an admitted sandbox.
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

/// Makes a sandbox in a new temporary folder whose name starts with `prefix`, seeds it with
/// `seed`, and marks it. The folder is removed when the returned value drops, so a seed that
/// fails (a copy naming a place outside the sandbox) leaves nothing to mount.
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

/// In the launching process (no [`SANDBOX_ENV`]): makes and seeds a sandbox, runs this program
/// again inside it with the same arguments, removes the sandbox, and returns the child's exit
/// code. In the sandboxed child returns `None`; the child must then [`admit`] itself.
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

/// Configures `cmd` to run inside the sandbox at `root`: every path variable
/// ([`path_variables`]) unset, then `HOME`, the XDG folders, the log folder, and the CLI socket
/// set to places inside it.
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

/// Admits this process into the sandbox [`SANDBOX_ENV`] names, refusing unless that folder holds
/// the marker and `HOME` and every path variable name places inside it.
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

/// Copies the generated fixture Library into `library` and checks this build opens it.
fn copy_fixture(library: &Path) -> Result<()> {
    let fixture = Path::new(FIXTURE_LIBRARY);
    if !LibraryStore::database_path(fixture).is_file() {
        bail!(
            "the fixture Library {} is missing; generate it with `cargo xtask fixtures`",
            fixture.display()
        );
    }
    copy_tree(fixture, library, |_| false)?;
    LibraryStore::open(library)
        .and_then(|mut store| store.validate_current_schema())
        .with_context(|| {
            format!(
                "the fixture Library {} is stale; regenerate it with `cargo xtask fixtures`",
                fixture.display()
            )
        })
}

/// Copies the Library at `source` into the sandbox as `kitling-desktop verify --library-copy`
/// does: its files but no database or lock, the database through SQLite's online backup, then
/// every path it names under `source` or `real_home` pointed into the sandbox and the copy
/// refused if it still names a place outside.
fn copy_library(source: &Path, real_home: &Path, paths: &SandboxPaths) -> Result<()> {
    let source = source
        .canonicalize()
        .with_context(|| format!("read the Library at {}", source.display()))?;
    let database = LibraryStore::database_path(&source);
    if !database.is_file() {
        bail!("{} holds no Library database", source.display());
    }
    copy_tree(&source, &paths.library, is_database_or_lock)?;
    snapshot_database(&database, &LibraryStore::database_path(&paths.library))?;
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

/// A SQLite database, one of its side files, or a lock, by name: never copied as bytes.
fn is_database_or_lock(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".db", ".sqlite", ".lock"]
        .iter()
        .any(|extension| lower.ends_with(extension))
        || lower.contains(".db-")
        || lower.contains(".sqlite-")
}

/// Copies the folder `from` to `to`, symlinks as symlinks (never followed), leaving out every
/// entry whose name `skip` accepts.
fn copy_tree(from: &Path, to: &Path, skip: fn(&str) -> bool) -> Result<()> {
    fs::create_dir_all(to).with_context(|| format!("create {}", to.display()))?;
    for entry in fs::read_dir(from).with_context(|| format!("read {}", from.display()))? {
        let entry = entry?;
        let name = entry.file_name();
        if skip(&name.to_string_lossy()) {
            continue;
        }
        let (source, target) = (entry.path(), to.join(&name));
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(&source)?, &target)?;
        } else if kind.is_dir() {
            copy_tree(&source, &target, skip)?;
        } else {
            fs::copy(&source, &target)
                .with_context(|| format!("copy {} to {}", source.display(), target.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seeds::CopyRefused;
    use std::collections::HashMap;

    /// Whether a refusal is the one a case expects.
    type Refusal = fn(&SandboxRefusal) -> bool;

    /// The environment the child of the sandbox at `root` starts with, from the launching
    /// process's `inherited` one.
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
        let cases: [(&str, HashMap<String, OsString>, Refusal); 4] = [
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

    /// A person's Library at `real_home/Library` whose recorded Harness home is `harness_home`.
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
        // Nothing the copy names lies outside the sandbox any more.
        seeds::confine_copy(
            &paths.library,
            &paths.home,
            &paths.root,
            &real_home,
            &Rewrite::new([])?,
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
