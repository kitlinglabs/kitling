//! Which harness files in a Project git has committed, and which now differ from git.
//!
//! Kitling never writes a
//! committed file on its own; only a version the person saved in Kitling may reach one, which
//! leaves a change for them to commit.
//!
//! Git is only read (`git ls-files`, `git status`), and never by a command that writes. When
//! unsure a file reads as committed: a folder in a repository git cannot read is never written.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use domain::library::{ProjectChange, ProjectChangeKind};
use domain::resource::{Resource, Scope, SourceOwnership};

use crate::error::{HarnessError, Result};
use crate::process::{BoundedError, find_program_in_path, run_with_deadline};

const READ_ONLY_CONFIGURATION: [&str; 10] = [
    "core.fsmonitor=false",
    "core.hooksPath=/dev/null",
    "core.untrackedCache=false",
    "core.sshCommand=/usr/bin/false",
    "core.askPass=",
    "core.pager=cat",
    "credential.interactive=false",
    "diff.external=",
    "gc.auto=0",
    "maintenance.auto=false",
];

const GIT_FALLBACK_BIN_DIRS: [&str; 3] = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"];

/// Maximum bytes read from a single read-only git query (`ls-files`, `status`, `config`).
const MAX_GIT_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

/// Who owns each of `paths` (absolute paths inside `project_root`), in the same order.
///
/// A Project outside any repository owns nothing for the team. Inside one, a path is the team's
/// when git tracks it or any file below it; a path outside the Project, a repository whose `.git`
/// cannot be read, or a `git` that cannot run or fails, reads as the team's.
#[must_use]
pub fn ownership_of(project_root: &Path, paths: &[PathBuf]) -> Vec<SourceOwnership> {
    if paths.is_empty() {
        return Vec::new();
    }
    match crate::project_exclude::repository(project_root) {
        Ok(None) => return vec![SourceOwnership::Uncommitted; paths.len()],
        Ok(Some(_)) => {}
        Err(error) => {
            tracing::warn!(
                project = %project_root.display(),
                error = %error,
                "could not read the Project's repository, so its harness files are left as the team's"
            );
            return vec![SourceOwnership::Committed; paths.len()];
        }
    }
    let index = index_stamp(project_root);
    let mut owners = vec![None; paths.len()];
    if let Some(index) = &index {
        let known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = known
            .get(project_root)
            .filter(|known| known.index == *index)
        {
            for (owner, path) in owners.iter_mut().zip(paths) {
                *owner = known.owners.get(path).copied();
            }
        }
    }
    let unknown = paths
        .iter()
        .zip(&owners)
        .filter(|(_, owner)| owner.is_none())
        .map(|(path, _)| path)
        .collect::<Vec<_>>();
    if !unknown.is_empty() {
        let relative = unknown
            .iter()
            .map(|path| relative_to(project_root, path))
            .collect::<Vec<_>>();
        let pathspecs = relative.iter().flatten().collect::<Vec<_>>();
        let tracked = match tracked_files(project_root, &pathspecs) {
            Ok(tracked) => tracked,
            Err(error) => {
                tracing::warn!(
                    project = %project_root.display(),
                    error = %error,
                    "git could not list the Project's tracked files, so its harness files are left as the team's"
                );
                return vec![SourceOwnership::Committed; paths.len()];
            }
        };
        let mut answers = unknown
            .iter()
            .zip(&relative)
            .map(|(path, relative)| {
                let owner = match relative {
                    Some(relative) if !tracks_at_or_below(&tracked, relative) => {
                        SourceOwnership::Uncommitted
                    }
                    _ => SourceOwnership::Committed,
                };
                ((*path).clone(), owner)
            })
            .collect::<HashMap<_, _>>();
        for (owner, path) in owners.iter_mut().zip(paths) {
            if owner.is_none() {
                *owner = answers.get(path).copied();
            }
        }
        // Tracked files change only with the index, so the answers stand until it does.
        if let Some(index) = index {
            let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
            let entry = known
                .entry(project_root.to_path_buf())
                .or_insert_with(|| Known {
                    index: index.clone(),
                    owners: HashMap::new(),
                });
            if entry.index != index {
                *entry = Known {
                    index,
                    owners: HashMap::new(),
                };
            }
            entry.owners.extend(answers.drain());
            drop(known);
        }
    }
    owners
        .into_iter()
        .map(|owner| owner.unwrap_or(SourceOwnership::Committed))
        .collect()
}

static KNOWN: LazyLock<Mutex<HashMap<PathBuf, Known>>> = LazyLock::new(Mutex::default);

struct Known {
    index: IndexStamp,
    owners: HashMap<PathBuf, SourceOwnership>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct IndexStamp {
    path: PathBuf,
    file: u64,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

fn index_stamp(project_root: &Path) -> Option<IndexStamp> {
    let checkout = project_root
        .ancestors()
        .find(|folder| folder.join(".git").symlink_metadata().is_ok())?;
    let dot_git = checkout.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        let text = std::fs::read_to_string(&dot_git).ok()?;
        checkout.join(
            text.lines()
                .find_map(|line| line.strip_prefix("gitdir:"))?
                .trim(),
        )
    };
    let path = git_dir.join("index");
    let metadata = std::fs::metadata(&path).ok()?;
    #[cfg(unix)]
    let file = std::os::unix::fs::MetadataExt::ino(&metadata);
    #[cfg(not(unix))]
    let file = 0;
    Some(IndexStamp {
        path,
        file,
        len: metadata.len(),
        modified: metadata.modified().ok(),
    })
}

fn tracks_at_or_below(tracked: &BTreeSet<PathBuf>, path: &Path) -> bool {
    tracked
        .range::<Path, _>((Bound::Included(path), Bound::Unbounded))
        .next()
        .is_some_and(|file| file.starts_with(path))
}

/// Refuses a write at `artifact` that would put an unapproved version over a committed file.
///
/// A committed Project source of `resource` takes only the version the person saved in
/// Kitling (or the very version committed, when its bytes already match), whether `artifact` is
/// that source's own location, lies inside it, or holds it. This is the one check every delivery
/// path (install, update, restore, shared and linked delivery) runs before it plans or writes, so
/// a receipt is never recorded there either.
pub fn refuse_committed_files(resource: &Resource, artifact: &Path) -> Result<()> {
    refuse_committed_sources(resource, artifact, |source| {
        !source.accepts_write_of(resource.bundle_digest.as_str())
    })
}

/// Refuses a write at `artifact` that would change bytes on disk in a committed Project source
/// the person has not saved in Kitling.
///
/// Recording a receipt over an already-identical committed copy is allowed so a later save in
/// Kitling can update it in place; changing even a single byte (for example, normalizing
/// frontmatter or line endings) is refused unless `approved_digest` matches `bundle_digest`.
pub fn refuse_committed_modification(resource: &Resource, artifact: &Path) -> Result<()> {
    refuse_committed_sources(resource, artifact, |source| {
        !source.accepts_modification_of(resource.bundle_digest.as_str())
    })
}

/// Whether `artifact` overlaps any committed Project source of `resource`.
#[must_use]
pub fn overlaps_committed_source(resource: &Resource, artifact: &Path) -> bool {
    overlaps_project_source(resource, artifact, |source| {
        !source.ownership.is_uncommitted()
    })
}

/// Whether `artifact` overlaps a committed Project source of `resource` holding the version the
/// person saved in Kitling: its files are the Resource's own, which that save approved writing
/// over, so a write there updates them rather than replacing files Kitling never recorded.
#[must_use]
pub(crate) fn overlaps_approved_committed_source(resource: &Resource, artifact: &Path) -> bool {
    overlaps_project_source(resource, artifact, |source| {
        !source.ownership.is_uncommitted()
            && source.accepts_modification_of(resource.bundle_digest.as_str())
    })
}

fn refuse_committed_sources(
    resource: &Resource,
    artifact: &Path,
    is_refused: impl Fn(&domain::resource::NativeSourceRef) -> bool,
) -> Result<()> {
    if overlaps_project_source(resource, artifact, is_refused) {
        return Err(HarnessError::CommittedFile {
            path: artifact.to_path_buf(),
        });
    }
    Ok(())
}

fn overlaps_project_source(
    resource: &Resource,
    artifact: &Path,
    matches_source: impl Fn(&domain::resource::NativeSourceRef) -> bool,
) -> bool {
    let artifact_spellings = spellings(artifact);
    let overlaps = |source: &Path| {
        spellings(source).iter().any(|source| {
            artifact_spellings
                .iter()
                .any(|artifact| artifact.starts_with(source) || source.starts_with(artifact))
        })
    };
    resource.sources.iter().any(|source| {
        source.scope == Scope::Project
            && matches_source(source)
            && (overlaps(Path::new(&source.logical_path)) || overlaps(Path::new(&source.real_path)))
    })
}

fn spellings(path: &Path) -> Vec<PathBuf> {
    let mut spellings = vec![path.to_path_buf()];
    if let Ok(physical) =
        crate::filesystem::artifact_files::canonicalize_parent_preserving_leaf(path)
        && physical != path
    {
        spellings.push(physical);
    }
    spellings
}

fn relative_to(project_root: &Path, path: &Path) -> Option<PathBuf> {
    if let Ok(relative) = path.strip_prefix(project_root) {
        return Some(relative.to_path_buf());
    }
    let canonical = project_root.canonicalize().ok()?;
    path.strip_prefix(canonical).ok().map(Path::to_path_buf)
}

#[derive(Debug, thiserror::Error)]
enum ListError {
    #[error("git could not run: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("git ls-files failed: {0}")]
    Failed(std::process::ExitStatus),
}

fn tracked_files(
    project_root: &Path,
    pathspecs: &[&PathBuf],
) -> std::result::Result<BTreeSet<PathBuf>, ListError> {
    if pathspecs.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut command = read_only_git(project_root)?;
    command.args(["ls-files", "-z", "--"]).args(
        pathspecs
            .iter()
            .map(|path| OsString::from(path.as_os_str())),
    );
    let output = output_within(command, GIT_DEADLINE)?;
    if !output.status.success() {
        return Err(ListError::Failed(output.status));
    }
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| PathBuf::from(String::from_utf8_lossy(name).into_owned()))
        .collect())
}

/// The value git reads for the configuration `key` in `repository` (`git config --get`), or
/// `None` when it is unset or git cannot run. Read-only.
pub(crate) fn git_config(repository: &Path, key: &str) -> Option<String> {
    let mut command = read_only_git(repository).ok()?;
    command.args(["config", "--get", "--", key]);
    let output = output_within(command, GIT_DEADLINE).ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// The longest one read-only git command may take. A repository on a stalled network disk, or a
/// huge one, must not hold up the refresh that asked.
const GIT_DEADLINE: Duration = Duration::from_secs(10);

fn output_within(mut command: Command, deadline: Duration) -> std::io::Result<Output> {
    match run_with_deadline(&mut command, deadline, MAX_GIT_OUTPUT_BYTES) {
        Ok(bounded) if bounded.stdout_truncated => Err(std::io::Error::other(
            "git output exceeded limit; refusing truncated ownership result",
        )),
        Ok(bounded) => Ok(Output {
            status: bounded.status,
            stdout: bounded.stdout,
            stderr: bounded.stderr,
        }),
        Err(BoundedError::Io(error)) => Err(error),
        Err(BoundedError::Timeout(elapsed)) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("git took longer than {}s", elapsed.as_secs()),
        )),
    }
}

fn resolve_git_program() -> std::io::Result<PathBuf> {
    find_program_in_path(
        std::env::var_os("PATH").as_deref(),
        "git",
        &GIT_FALLBACK_BIN_DIRS,
    )
    .ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "git was not found in any absolute PATH or system bin directory",
        )
    })
}

fn read_only_git(project_root: &Path) -> std::io::Result<Command> {
    let git = resolve_git_program()?;
    let mut command = Command::new(git);
    command
        .env_clear()
        .envs(
            ["PATH", "HOME"]
                .into_iter()
                .filter_map(|name| std::env::var_os(name).map(|value| (name, value))),
        )
        // Names are matched as written, never as patterns; git takes no lock and asks nothing.
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("LANG", "C")
        .current_dir(project_root)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    for setting in READ_ONLY_CONFIGURATION {
        command.args(["-c", setting]);
    }
    Ok(command)
}

const MAX_CHANGES: usize = 50;

/// The committed files under `folders` that differ from git: the changes left to commit.
///
/// `folders` are absolute paths inside `project_root`, such as its agent folders. This is
/// `git status`, read-only, ignoring untracked
/// files. A Project outside a repository, or a git that cannot run, has none to report.
#[must_use]
pub fn changes_to_commit(project_root: &Path, folders: &[PathBuf]) -> Vec<ProjectChange> {
    git_status(project_root, folders, Untracked::Ignored)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Untracked {
    Ignored,
    Listed,
}

pub(crate) fn git_status(
    project_root: &Path,
    folders: &[PathBuf],
    untracked: Untracked,
) -> Vec<ProjectChange> {
    if !matches!(
        crate::project_exclude::repository(project_root),
        Ok(Some(_))
    ) {
        return Vec::new();
    }
    let pathspecs = folders
        .iter()
        .filter_map(|folder| relative_to(project_root, folder))
        .collect::<Vec<_>>();
    if pathspecs.is_empty() {
        return Vec::new();
    }
    let Ok(mut command) = read_only_git(project_root) else {
        return Vec::new();
    };
    command
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            match untracked {
                Untracked::Ignored => "--untracked-files=no",
                Untracked::Listed => "--untracked-files=all",
            },
            "--",
        ])
        .args(
            pathspecs
                .iter()
                .map(|path| OsString::from(path.as_os_str())),
        );
    let output = match output_within(command, GIT_DEADLINE) {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            tracing::debug!(status = %output.status, "git status failed for a Project");
            return Vec::new();
        }
        Err(error) => {
            tracing::debug!(%error, "git could not run for a Project's changes");
            return Vec::new();
        }
    };
    parse_status(&output.stdout)
}

fn parse_status(stdout: &[u8]) -> Vec<ProjectChange> {
    let mut changes = Vec::new();
    let mut entries = stdout.split(|byte| *byte == 0);
    while let Some(entry) = entries.next() {
        if entry.len() <= 3 {
            continue;
        }
        let (status, path) = entry.split_at(3);
        let kind = if status.contains(&b'D') {
            ProjectChangeKind::Deleted
        } else {
            ProjectChangeKind::Changed
        };
        if status.first() == Some(&b'R') || status.first() == Some(&b'C') {
            // The old path of a rename or copy is the next entry.
            entries.next();
        }
        changes.push(ProjectChange {
            path: String::from_utf8_lossy(path).into_owned(),
            kind,
        });
        if changes.len() == MAX_CHANGES {
            break;
        }
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::TestResult;
    use std::fs;
    use std::time::Instant;

    fn git(repository: &Path, args: &[&str]) -> TestResult {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=Kitling Test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(repository)
            .stdin(Stdio::null())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("git {args:?} failed: {status}").into())
        }
    }

    fn skill(project: &Path, name: &str) -> TestResult<PathBuf> {
        let folder = project.join(".claude/skills").join(name);
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("SKILL.md"), format!("# {name}\n"))?;
        Ok(folder)
    }

    #[test]
    fn git_decides_which_files_are_committed() -> TestResult {
        let root = tempfile::tempdir()?;
        let project = root.path().join("app");
        let committed = skill(&project, "deploy")?;
        fs::write(project.join(".gitignore"), ".claude/skills/scratch/\n")?;
        git(&project, &["init", "--quiet"])?;
        git(&project, &["add", "."])?;
        git(&project, &["commit", "--quiet", "-m", "Add deploy"])?;
        let untracked = skill(&project, "notes")?;
        let ignored = skill(&project, "scratch")?;
        // A tracked file inside an otherwise ignored folder is still the team's.
        let forced = skill(&project, "forced")?;
        fs::write(project.join(".gitignore"), ".claude/skills/forced/\n")?;
        git(
            &project,
            &["add", "--force", ".claude/skills/forced/SKILL.md"],
        )?;

        assert_eq!(
            ownership_of(
                &project,
                &[
                    committed,
                    untracked,
                    ignored,
                    forced,
                    project.join("CLAUDE.md")
                ]
            ),
            [
                SourceOwnership::Committed,
                SourceOwnership::Uncommitted,
                SourceOwnership::Uncommitted,
                SourceOwnership::Committed,
                SourceOwnership::Uncommitted,
            ]
        );
        Ok(())
    }

    #[test]
    fn a_folder_outside_any_repository_is_uncommitted() -> TestResult {
        let root = tempfile::tempdir()?;
        let project = root.path().join("app");
        let folder = skill(&project, "deploy")?;

        assert_eq!(
            ownership_of(&project, &[folder]),
            [SourceOwnership::Uncommitted]
        );
        Ok(())
    }

    #[test]
    fn a_repository_git_cannot_read_reads_as_committed() -> TestResult {
        let root = tempfile::tempdir()?;
        let project = root.path().join("app");
        let folder = skill(&project, "deploy")?;
        // Shaped like a repository for Kitling's lookup, but git cannot open it.
        fs::create_dir_all(project.join(".git/objects"))?;
        fs::write(project.join(".git/HEAD"), "not a reference\n")?;

        assert_eq!(
            ownership_of(&project, &[folder]),
            [SourceOwnership::Committed]
        );
        Ok(())
    }

    #[test]
    fn a_path_outside_the_project_reads_as_committed() -> TestResult {
        let root = tempfile::tempdir()?;
        let project = root.path().join("app");
        fs::create_dir_all(&project)?;
        git(&project, &["init", "--quiet"])?;

        assert_eq!(
            ownership_of(&project, &[root.path().join("elsewhere")]),
            [SourceOwnership::Committed]
        );
        Ok(())
    }

    #[test]
    fn changes_to_commit_lists_committed_files_that_differ() -> TestResult {
        let root = tempfile::tempdir()?;
        let project = root.path().join("comfy-app");
        let skills = project.join(".claude/skills");
        fs::create_dir_all(skills.join("deploy"))?;
        fs::create_dir_all(skills.join("review"))?;
        fs::write(skills.join("deploy/SKILL.md"), "# Deploy\n")?;
        fs::write(skills.join("review/SKILL.md"), "# Review\n")?;
        fs::write(project.join("README.md"), "# comfy-app\n")?;
        git(&project, &["init", "--quiet"])?;
        git(&project, &["add", "."])?;
        git(&project, &["commit", "--quiet", "-m", "Start"])?;
        let folders = [project.join(".claude")];
        assert_eq!(changes_to_commit(&project, &folders), []);

        fs::write(skills.join("deploy/SKILL.md"), "# Deploy, edited\n")?;
        fs::remove_dir_all(skills.join("review"))?;
        fs::create_dir_all(skills.join("notes"))?;
        fs::write(skills.join("notes/SKILL.md"), "# Notes\n")?;
        fs::write(project.join("README.md"), "# changed\n")?;

        let mut changes = changes_to_commit(&project, &folders);
        changes.sort_by(|left, right| left.path.cmp(&right.path));
        assert_eq!(
            changes,
            [
                ProjectChange {
                    path: ".claude/skills/deploy/SKILL.md".into(),
                    kind: ProjectChangeKind::Changed,
                },
                ProjectChange {
                    path: ".claude/skills/review/SKILL.md".into(),
                    kind: ProjectChangeKind::Deleted,
                },
            ]
        );

        let elsewhere = root.path().join("not-a-repository");
        fs::create_dir_all(elsewhere.join(".claude"))?;
        assert_eq!(
            changes_to_commit(&elsewhere, &[elsewhere.join(".claude")]),
            []
        );
        Ok(())
    }

    #[test]
    fn a_rename_reports_its_new_path_once() {
        let changes = parse_status(b"R  new/SKILL.md\0old/SKILL.md\0 D gone/SKILL.md\0");
        assert_eq!(
            changes,
            [
                ProjectChange {
                    path: "new/SKILL.md".into(),
                    kind: ProjectChangeKind::Changed,
                },
                ProjectChange {
                    path: "gone/SKILL.md".into(),
                    kind: ProjectChangeKind::Deleted,
                },
            ]
        );
    }

    #[test]
    fn a_short_old_path_never_swallows_the_next_change() {
        let changes = parse_status(b"R  .claude/skills/x\0x\0 M .claude/skills/y/SKILL.md\0");
        assert_eq!(
            changes,
            [
                ProjectChange {
                    path: ".claude/skills/x".into(),
                    kind: ProjectChangeKind::Changed,
                },
                ProjectChange {
                    path: ".claude/skills/y/SKILL.md".into(),
                    kind: ProjectChangeKind::Changed,
                },
            ]
        );
    }

    #[test]
    fn a_git_past_its_deadline_is_stopped() {
        let mut command = Command::new("sleep");
        command.arg("30");
        let started = Instant::now();
        let outcome = output_within(command, Duration::ZERO);
        assert!(
            matches!(&outcome, Err(error) if error.kind() == std::io::ErrorKind::TimedOut),
            "{outcome:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn ownership_is_asked_again_once_the_index_changes() -> TestResult {
        let root = tempfile::tempdir()?;
        let project = root.path().join("app");
        fs::create_dir_all(&project)?;
        fs::write(project.join("README.md"), "# app\n")?;
        git(&project, &["init", "--quiet"])?;
        git(&project, &["add", "."])?;
        git(&project, &["commit", "--quiet", "-m", "Start"])?;
        let folder = skill(&project, "deploy")?;
        let paths = [folder];
        assert_eq!(
            ownership_of(&project, &paths),
            [SourceOwnership::Uncommitted]
        );
        assert_eq!(
            ownership_of(&project, &paths),
            [SourceOwnership::Uncommitted]
        );

        git(&project, &["add", "."])?;
        assert_eq!(ownership_of(&project, &paths), [SourceOwnership::Committed]);
        Ok(())
    }
}
