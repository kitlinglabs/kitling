//! Keeping Kitling's copies in a Project out of git for this clone only.
//!
//! Each copy Kitling writes into a Project is listed in the repository's `info/exclude`, git's
//! ignore list for one clone: it is never committed, so teammates see nothing and `git status`
//! stays clean. Kitling keeps its lines in one marked block and never touches `.gitignore` or
//! any line outside that block. A folder that is not in a git repository needs nothing.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::error::{HarnessError, Result};
use crate::filesystem::confinement::{
    ensure_parent_directories, read_record, replace_file_atomically,
};

/// First line of Kitling's block in `info/exclude`.
const BLOCK_START: &str = "# Kitling: copies for this clone only (written by Kitling)";
/// Last line of Kitling's block.
const BLOCK_END: &str = "# End of Kitling's copies";
/// Largest `info/exclude` or `.git` file read; real ones are far smaller.
const MAX_RECORD_BYTES: u64 = 1024 * 1024;

/// Whether a copy is one file or a folder, which git patterns tell apart with a trailing `/`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArtifactShape {
    /// A single file, such as an agent's Markdown file.
    File,
    /// A folder, such as a skill's folder.
    Folder,
}

/// Lists `artifact` in the `info/exclude` of the repository holding `project`.
///
/// # Errors
///
/// Returns an error when the exclude file cannot be read or written safely.
pub fn exclude(project: &Path, artifact: &Path, shape: ArtifactShape) -> Result<()> {
    update(project, artifact, shape, Change::Add)
}

/// Removes `artifact` from Kitling's block in the repository's `info/exclude`.
///
/// # Errors
///
/// Returns an error when the exclude file cannot be read or written safely.
pub fn include(project: &Path, artifact: &Path, shape: ArtifactShape) -> Result<()> {
    update(project, artifact, shape, Change::Remove)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Change {
    Add,
    Remove,
}

fn update(project: &Path, artifact: &Path, shape: ArtifactShape, change: Change) -> Result<()> {
    let Some((repository, common)) = repository(project)? else {
        return Ok(());
    };
    let Some(pattern) = pattern(&repository, artifact, shape) else {
        return Ok(());
    };
    // Linked worktrees share one `info/exclude`: a line stays while another checkout still
    // holds a copy at the same place, so removing one checkout's copy never shows another's.
    if change == Change::Remove
        && let Ok(relative) = artifact.strip_prefix(&repository)
        && checkouts(&common)
            .iter()
            .any(|checkout| !same_folder(checkout, &repository) && checkout.join(relative).exists())
    {
        return Ok(());
    }
    let path = common.join("info").join("exclude");
    // Someone else may edit the file between the read and the swap: the swap happens only while
    // it still holds what was read, and a lost race starts over from the new contents.
    for _ in 0..MAX_UPDATE_ATTEMPTS {
        let current = read_exclude(&path)?;
        let updated = with_pattern(current.as_deref().unwrap_or_default(), &pattern, change);
        if updated == current.as_deref().unwrap_or_default() {
            return Ok(());
        }
        let unchanged = || read_exclude(&path).is_ok_and(|now| now == current);
        ensure_parent_directories(&common, &path)?;
        if replace_file_atomically(&common, &path, &updated, unchanged)? {
            return Ok(());
        }
    }
    Err(HarnessError::SourceChanged(path))
}

/// How often an exclude update starts over after the file changed under it.
const MAX_UPDATE_ATTEMPTS: usize = 3;

/// The bytes of the `info/exclude` at `path`, `None` when there is none.
fn read_exclude(path: &Path) -> Result<Option<Vec<u8>>> {
    read_record(path, MAX_RECORD_BYTES).map_err(|error| error.at(path))
}

/// The git pattern for `artifact`, anchored at the repository root: `/.agents/skills/review/`.
/// `None` when the artifact is not inside the repository or its path is not plain text.
fn pattern(repository: &Path, artifact: &Path, shape: ArtifactShape) -> Option<String> {
    let relative = artifact.strip_prefix(repository).ok()?;
    let parts = relative
        .components()
        .map(|component| match component {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    if parts.is_empty() {
        return None;
    }
    let mut pattern = format!("/{}", parts.join("/"));
    if shape == ArtifactShape::Folder {
        pattern.push('/');
    }
    Some(pattern)
}

/// `current` with `pattern` added to or removed from Kitling's block. Every line outside the
/// block is kept byte for byte (patterns need not be UTF-8); an emptied block is removed.
fn with_pattern(current: &[u8], pattern: &str, change: Change) -> Vec<u8> {
    let (start, end, pattern) = (
        BLOCK_START.as_bytes(),
        BLOCK_END.as_bytes(),
        pattern.as_bytes(),
    );
    let mut before = Vec::new();
    let mut ours = Vec::new();
    let mut after = Vec::new();
    let mut section = 0;
    let mut lines = current.split(|byte| *byte == b'\n').collect::<Vec<_>>();
    if lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    for line in lines {
        let bare = line.strip_suffix(b"\r").unwrap_or(line);
        match section {
            0 if bare == start => section = 1,
            1 if bare == end => section = 2,
            0 => before.push(line),
            // Kitling's lines are anchored paths: anything else ends a block whose end marker
            // was deleted, so the user's own lines are never taken in.
            1 if bare.starts_with(b"/") => ours.push(bare),
            1 => {
                section = 2;
                after.push(line);
            }
            _ => after.push(line),
        }
    }
    match change {
        Change::Add if !ours.contains(&pattern) => ours.push(pattern),
        Change::Remove => ours.retain(|line| *line != pattern),
        Change::Add => {}
    }
    ours.sort_unstable();
    let mut lines = before;
    if !ours.is_empty() {
        lines.push(start);
        lines.extend(ours);
        lines.push(end);
    }
    lines.extend(after);
    let mut text = lines.join(&b'\n');
    if !text.is_empty() {
        text.push(b'\n');
    }
    text
}

/// The repository holding `project` (the nearest folder at or above it with a `.git`), with
/// the folder holding its shared files (`info/exclude` among them): `.git` itself, or for a
/// linked worktree the main repository's, named by its `commondir`. `None` outside a
/// repository, or when what `.git` names does not look like a git folder.
pub(crate) fn repository(project: &Path) -> Result<Option<(PathBuf, PathBuf)>> {
    for folder in project.ancestors() {
        let dot_git = folder.join(".git");
        let metadata = match fs::symlink_metadata(&dot_git) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(source) => {
                return Err(HarnessError::Io {
                    path: dot_git,
                    source,
                });
            }
        };
        let git_dir = if metadata.is_dir() {
            dot_git
        } else if metadata.is_file() {
            // A worktree's `.git` file: `gitdir: <path>`, relative to the worktree.
            let Some(target) = read_text(&dot_git)?.and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("gitdir:"))
                    .map(|path| folder.join(path.trim()))
            }) else {
                return Ok(None);
            };
            target
        } else {
            return Ok(None);
        };
        let common = read_text(&git_dir.join("commondir"))?
            .map(|text| git_dir.join(text.trim()))
            .unwrap_or(git_dir);
        return Ok(looks_like_git(&common).then(|| (folder.to_path_buf(), common)));
    }
    Ok(None)
}

/// The main checkout of the repository holding `folder`, also from a linked worktree.
///
/// That is the folder whose `.git` the repository lives in: a worktree is the same repository
/// checked out again. A bare repository's worktree has no main checkout and names itself.
/// Reads `.git` and never runs git. `None` outside a repository or when `.git` cannot be read.
#[must_use]
pub fn main_checkout(folder: &Path) -> Option<PathBuf> {
    let (checkout, common) = repository(folder).ok().flatten()?;
    let common = fs::canonicalize(&common).unwrap_or(common);
    if common.file_name() == Some(std::ffi::OsStr::new(".git")) {
        common.parent().map(Path::to_path_buf)
    } else {
        Some(checkout)
    }
}

/// Every checkout of the repository whose shared git folder is `common`: the main one (the
/// folder holding `.git`) and each linked worktree it records.
fn checkouts(common: &Path) -> Vec<PathBuf> {
    let Ok(common) = fs::canonicalize(common) else {
        return Vec::new();
    };
    let main = (common.file_name() == Some(std::ffi::OsStr::new(".git")))
        .then(|| common.parent().map(Path::to_path_buf))
        .flatten();
    let linked = fs::read_dir(common.join("worktrees"))
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let record = entry.ok()?.path();
            let gitdir = read_text(&record.join("gitdir")).ok()??;
            // Git may record the path relative to this record's folder.
            record.join(gitdir.trim()).parent().map(Path::to_path_buf)
        });
    main.into_iter().chain(linked).collect()
}

fn same_folder(left: &Path, right: &Path) -> bool {
    left == right
        || matches!(
            (fs::canonicalize(left), fs::canonicalize(right)),
            (Ok(left), Ok(right)) if left == right
        )
}

/// Whether `folder` is a repository's git folder: it has `HEAD` and `objects/`. Guards against a
/// `.git` file naming some other folder, which Kitling would otherwise write into.
fn looks_like_git(folder: &Path) -> bool {
    let is = |name: &str, dir: bool| {
        fs::symlink_metadata(folder.join(name)).is_ok_and(|metadata| {
            if dir {
                metadata.is_dir()
            } else {
                metadata.is_file()
            }
        })
    };
    is("HEAD", false) && is("objects", true)
}

fn read_text(path: &Path) -> Result<Option<String>> {
    read_record(path, MAX_RECORD_BYTES)
        .map(|bytes| bytes.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
        .map_err(|error| error.at(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    fn repository() -> std::result::Result<tempfile::TempDir, Box<dyn std::error::Error>> {
        let project = tempfile::tempdir()?;
        fs::create_dir_all(project.path().join(".git/info"))?;
        fs::create_dir_all(project.path().join(".git/objects"))?;
        fs::write(project.path().join(".git/HEAD"), "ref: refs/heads/main\n")?;
        Ok(project)
    }

    fn exclude_file(project: &Path) -> std::result::Result<String, Box<dyn std::error::Error>> {
        Ok(fs::read_to_string(project.join(".git/info/exclude"))?)
    }

    #[test]
    fn a_copy_is_listed_once_and_the_users_lines_are_kept() -> TestResult {
        let project = repository()?;
        fs::write(project.path().join(".git/info/exclude"), "*.log\n")?;
        let copy = project.path().join(".agents/skills/review");

        exclude(project.path(), &copy, ArtifactShape::Folder)?;
        exclude(project.path(), &copy, ArtifactShape::Folder)?;

        assert_eq!(
            exclude_file(project.path())?,
            format!("*.log\n{BLOCK_START}\n/.agents/skills/review/\n{BLOCK_END}\n")
        );
        Ok(())
    }

    #[test]
    fn removing_the_last_copy_removes_the_block() -> TestResult {
        let project = repository()?;
        fs::write(project.path().join(".git/info/exclude"), "*.log\n")?;
        let agent = project.path().join(".cursor/agents/cartographer.md");
        exclude(project.path(), &agent, ArtifactShape::File)?;

        include(project.path(), &agent, ArtifactShape::File)?;

        assert_eq!(exclude_file(project.path())?, "*.log\n");
        Ok(())
    }

    #[test]
    fn a_worktree_writes_to_the_main_repositorys_exclude_file() -> TestResult {
        let main = repository()?;
        let worktree = tempfile::tempdir()?;
        let worktree_git = main.path().join(".git/worktrees/feature");
        fs::create_dir_all(&worktree_git)?;
        fs::write(worktree_git.join("commondir"), "../..\n")?;
        fs::write(
            worktree.path().join(".git"),
            format!("gitdir: {}\n", worktree_git.display()),
        )?;

        exclude(
            worktree.path(),
            &worktree.path().join(".agents/skills/review"),
            ArtifactShape::Folder,
        )?;

        assert!(exclude_file(main.path())?.contains("/.agents/skills/review/"));
        Ok(())
    }

    /// A linked worktree is the same repository checked out again: it names the main checkout,
    /// as a folder inside the main checkout does.
    #[test]
    fn a_worktree_names_its_main_checkout() -> TestResult {
        let main = repository()?;
        let worktree = tempfile::tempdir()?;
        let worktree_git = main.path().join(".git/worktrees/evals");
        fs::create_dir_all(&worktree_git)?;
        fs::write(worktree_git.join("commondir"), "../..\n")?;
        fs::write(
            worktree.path().join(".git"),
            format!("gitdir: {}\n", worktree_git.display()),
        )?;
        fs::create_dir_all(worktree.path().join("crates/app"))?;
        let canonical = |path: &Path| fs::canonicalize(path).ok();

        assert_eq!(
            main_checkout(&worktree.path().join("crates/app"))
                .as_deref()
                .and_then(canonical),
            canonical(main.path())
        );
        assert_eq!(
            main_checkout(main.path()).as_deref().and_then(canonical),
            canonical(main.path())
        );
        let outside = tempfile::tempdir()?;
        assert_eq!(main_checkout(outside.path()), None);
        Ok(())
    }

    #[test]
    fn a_project_inside_a_larger_repository_is_anchored_at_its_root() -> TestResult {
        let repository = repository()?;
        let project = repository.path().join("apps/web");
        fs::create_dir_all(&project)?;

        exclude(
            &project,
            &project.join(".agents/skills/review"),
            ArtifactShape::Folder,
        )?;

        assert!(exclude_file(repository.path())?.contains("/apps/web/.agents/skills/review/"));
        Ok(())
    }

    #[test]
    fn a_git_file_naming_a_folder_that_is_not_git_is_ignored() -> TestResult {
        let project = tempfile::tempdir()?;
        let elsewhere = tempfile::tempdir()?;
        fs::write(
            project.path().join(".git"),
            format!("gitdir: {}\n", elsewhere.path().display()),
        )?;

        exclude(
            project.path(),
            &project.path().join(".agents/skills/review"),
            ArtifactShape::Folder,
        )?;

        assert!(!elsewhere.path().join("info/exclude").exists());
        Ok(())
    }

    #[test]
    fn a_deleted_end_marker_never_takes_in_the_users_lines() {
        let current = format!("{BLOCK_START}\n/.agents/skills/review/\n*.log\n");
        let updated = with_pattern(current.as_bytes(), "/.cursor/skills/review/", Change::Add);
        let updated = String::from_utf8_lossy(&updated);
        assert!(updated.ends_with("*.log\n"), "{updated}");
        assert!(updated.contains("/.cursor/skills/review/"));
    }

    #[test]
    fn the_users_lines_are_kept_byte_for_byte() -> TestResult {
        let project = repository()?;
        let users = b"caf\xe9-*.log\r\n# notes\n".as_slice();
        fs::write(project.path().join(".git/info/exclude"), users)?;
        let copy = project.path().join(".agents/skills/review");

        exclude(project.path(), &copy, ArtifactShape::Folder)?;
        include(project.path(), &copy, ArtifactShape::Folder)?;

        assert_eq!(fs::read(project.path().join(".git/info/exclude"))?, users);
        Ok(())
    }

    #[test]
    fn a_folder_outside_a_repository_needs_nothing() -> TestResult {
        let project = tempfile::tempdir()?;
        exclude(
            project.path(),
            &project.path().join(".agents/skills/review"),
            ArtifactShape::Folder,
        )?;
        assert!(!project.path().join(".git").exists());
        Ok(())
    }

    #[test]
    fn a_line_stays_while_another_checkout_still_holds_the_copy() -> TestResult {
        let main = repository()?;
        let worktree = tempfile::tempdir()?;
        let worktree_git = main.path().join(".git/worktrees/feature");
        fs::create_dir_all(&worktree_git)?;
        fs::write(worktree_git.join("commondir"), "../..\n")?;
        fs::write(
            worktree_git.join("gitdir"),
            format!("{}\n", worktree.path().join(".git").display()),
        )?;
        fs::write(
            worktree.path().join(".git"),
            format!("gitdir: {}\n", worktree_git.display()),
        )?;
        let main_copy = main.path().join(".agents/skills/review");
        let worktree_copy = worktree.path().join(".agents/skills/review");
        fs::create_dir_all(&main_copy)?;
        exclude(main.path(), &main_copy, ArtifactShape::Folder)?;

        include(worktree.path(), &worktree_copy, ArtifactShape::Folder)?;
        assert!(
            exclude_file(main.path())?.contains("/.agents/skills/review/"),
            "the main checkout still holds its copy"
        );

        fs::remove_dir_all(&main_copy)?;
        include(main.path(), &main_copy, ArtifactShape::Folder)?;
        assert!(!exclude_file(main.path())?.contains("/.agents/skills/review/"));
        Ok(())
    }
}
