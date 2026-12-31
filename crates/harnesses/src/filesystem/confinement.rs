//! Root confinement: validated relative paths and no-follow directory operations.

use crate::error::IoContext;
use crate::error::{HarnessError, Result};
#[cfg(unix)]
use rustix::fs::{
    AtFlags, CWD, Mode, OFlags, RenameFlags, fchmod, linkat, mkdirat, openat, renameat,
    renameat_with, unlinkat,
};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

pub(crate) fn validate_root(root: &Path) -> Result<()> {
    if !root.is_absolute() {
        return Err(HarnessError::InvalidRoot(root.to_path_buf()));
    }
    let metadata = fs::symlink_metadata(root).at(root)?;
    if metadata.file_type().is_symlink() {
        return Err(HarnessError::SymbolicLink(root.to_path_buf()));
    }
    if !metadata.is_dir() {
        return Err(HarnessError::InvalidRoot(root.to_path_buf()));
    }
    Ok(())
}

pub(crate) fn safe_relative(path: &str) -> Result<PathBuf> {
    if path.is_empty() || path.contains('\0') || path.contains('\\') {
        return Err(HarnessError::UnsafeRelativePath(path.to_owned()));
    }
    let value = Path::new(path);
    if value.is_absolute()
        || value.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(HarnessError::UnsafeRelativePath(path.to_owned()));
    }
    if value
        .components()
        .any(|component| matches!(component, Component::CurDir))
    {
        return Err(HarnessError::UnsafeRelativePath(path.to_owned()));
    }
    Ok(value.to_path_buf())
}

pub(crate) fn confined_join(root: &Path, relative: &str) -> Result<PathBuf> {
    validate_root(root)?;
    let relative = safe_relative(relative)?;
    let joined = root.join(relative);
    if !joined.starts_with(root) || joined == root {
        return Err(HarnessError::PathEscapesRoot {
            root: root.to_path_buf(),
            path: joined,
        });
    }
    Ok(joined)
}

pub(crate) fn validate_confined_absolute(root: &Path, path: &Path) -> Result<()> {
    validate_root(root)?;
    if !path.is_absolute() || !path.starts_with(root) || path == root {
        return Err(HarnessError::PathEscapesRoot {
            root: root.to_path_buf(),
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn descriptor_error(path: &Path, error: rustix::io::Errno) -> HarnessError {
    HarnessError::Io {
        path: path.to_path_buf(),
        source: std::io::Error::from_raw_os_error(error.raw_os_error()),
    }
}

#[cfg(unix)]
pub(super) fn no_follow_directory_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW
}

#[cfg(unix)]
pub(super) type DirectoryIdentity = (u64, u64);

#[cfg(unix)]
pub(super) fn validated_directory_identity(path: &Path) -> Result<DirectoryIdentity> {
    let metadata = fs::symlink_metadata(path).at(path)?;
    if metadata.file_type().is_symlink() {
        return Err(HarnessError::SymbolicLink(path.to_path_buf()));
    }
    if !metadata.is_dir() {
        return Err(HarnessError::InvalidRoot(path.to_path_buf()));
    }
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(unix)]
pub(super) fn opened_directory_identity(
    directory: &rustix::fd::OwnedFd,
    path: &Path,
) -> Result<DirectoryIdentity> {
    let cloned = directory.try_clone().at(path)?;
    let file = std::fs::File::from(cloned);
    let metadata = file.metadata().at(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(unix)]
pub(super) fn open_directory_without_following(
    path: &Path,
    expected_identity: DirectoryIdentity,
) -> Result<rustix::fd::OwnedFd> {
    let canonical = fs::canonicalize(path).at(path)?;
    engine::folder_access::refuse_waiting(&canonical).at(path)?;
    if !canonical.is_absolute() {
        return Err(HarnessError::InvalidRoot(path.to_path_buf()));
    }
    // One open, not one per component: the identity check below is what proves the descriptor
    // is the validated directory. A component swapped for a symlink after `canonicalize` leads
    // to a directory with another identity, which is refused; one that leads back to the same
    // directory opened what was validated.
    let directory = openat(CWD, &canonical, no_follow_directory_flags(), Mode::empty())
        .map_err(|error| descriptor_error(path, error))?;
    if opened_directory_identity(&directory, path)? != expected_identity {
        return Err(HarnessError::TargetChanged(path.to_path_buf()));
    }
    Ok(directory)
}

#[cfg(unix)]
pub(crate) fn open_confined_parent(
    root: &Path,
    path: &Path,
) -> Result<(rustix::fd::OwnedFd, PathBuf)> {
    let expected_root_identity = validated_directory_identity(root)?;
    validate_confined_absolute(root, path)?;
    let relative = path
        .strip_prefix(root)
        .map_err(|_| HarnessError::PathEscapesRoot {
            root: root.to_path_buf(),
            path: path.to_path_buf(),
        })?;
    let mut components = relative.components();
    let Some(Component::Normal(name)) = components.next_back() else {
        return Err(HarnessError::TargetShape(path.to_path_buf()));
    };
    let mut directory = open_directory_without_following(root, expected_root_identity)?;
    for component in components {
        let Component::Normal(parent) = component else {
            return Err(HarnessError::PathEscapesRoot {
                root: root.to_path_buf(),
                path: path.to_path_buf(),
            });
        };
        directory = openat(
            &directory,
            parent,
            no_follow_directory_flags(),
            Mode::empty(),
        )
        .map_err(|error| descriptor_error(path, error))?;
    }
    Ok((directory, PathBuf::from(name)))
}

/// Submits a file's or directory's writes and orders them ahead of every later write, so each
/// phase of a transaction reaches the drive before the next one (renames, links, and unlinks
/// inside a directory included).
///
/// On Apple platforms this is `F_BARRIERFSYNC`: it does not wait for the drive to empty its
/// cache, so a power loss may undo the newest commits, each whole. Filesystems that reject it
/// get the full device flush, and those that reject that a plain `fsync`.
#[cfg(unix)]
pub(super) fn sync_directory(descriptor: impl rustix::fd::AsFd, path: &Path) -> Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        if !relaxed_device_flush()
            && (nix::fcntl::fcntl(&descriptor, nix::fcntl::FcntlArg::F_BARRIERFSYNC).is_ok()
                || rustix::fs::fcntl_fullfsync(&descriptor).is_ok())
        {
            return Ok(());
        }
    }
    rustix::fs::fsync(descriptor).map_err(|error| descriptor_error(path, error))
}

/// Whether this process replaces device flushes and barriers with a plain `fsync`.
///
/// Only debug builds started with `KITLING_TEST_RELAXED_DURABILITY=1` do, which
/// `.cargo/config.toml` sets for processes cargo runs (tests). Crash tests inject crashes as
/// panics, so none can observe the device flush, while on macOS it serializes every parallel
/// test on the drive. Release builds always flush. `storage::durability` has the same switch.
#[cfg(debug_assertions)]
pub(super) fn relaxed_device_flush() -> bool {
    static RELAXED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *RELAXED.get_or_init(|| {
        std::env::var_os("KITLING_TEST_RELAXED_DURABILITY").is_some_and(|value| value == "1")
    })
}

#[cfg(not(debug_assertions))]
pub(super) const fn relaxed_device_flush() -> bool {
    false
}

pub(super) fn sync_parent(root: &Path, path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let (parent, _) = open_confined_parent(root, path)?;
        sync_directory(&parent, path)
    }
    #[cfg(not(unix))]
    {
        let _ = (root, path);
        Ok(())
    }
}

/// The confined parents of `from` and `to` and their names, the parent walked to once when
/// both share it (a rename aside in one folder, as every quarantine is).
#[cfg(unix)]
fn open_confined_parents(
    root: &Path,
    from: &Path,
    to: &Path,
) -> Result<(
    rustix::fd::OwnedFd,
    PathBuf,
    Option<rustix::fd::OwnedFd>,
    PathBuf,
)> {
    let (from_parent, from_name) = open_confined_parent(root, from)?;
    if from.parent() == to.parent() {
        validate_confined_absolute(root, to)?;
        let to_name = to
            .file_name()
            .map(PathBuf::from)
            .ok_or_else(|| HarnessError::TargetShape(to.to_path_buf()))?;
        return Ok((from_parent, from_name, None, to_name));
    }
    let (to_parent, to_name) = open_confined_parent(root, to)?;
    Ok((from_parent, from_name, Some(to_parent), to_name))
}

pub(super) fn confined_rename(root: &Path, from: &Path, to: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let (from_parent, from_name, other_parent, to_name) =
            open_confined_parents(root, from, to)?;
        let to_parent = other_parent.as_ref().unwrap_or(&from_parent);
        renameat(&from_parent, &from_name, to_parent, &to_name)
            .map_err(|error| descriptor_error(to, error))?;
        sync_directory(to_parent, to)?;
        if from.parent() != to.parent() {
            sync_directory(&from_parent, from)?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        validate_confined_absolute(root, from)?;
        validate_confined_absolute(root, to)?;
        fs::rename(from, to).at(to)
    }
}

/// [`confined_rename`] without its flush: the caller flushes the folder ([`sync_parent`])
/// before anything depends on the new name, as a run of removals does once for every
/// quarantine in a folder.
pub(super) fn confined_rename_unflushed(root: &Path, from: &Path, to: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let (from_parent, from_name, other_parent, to_name) =
            open_confined_parents(root, from, to)?;
        let to_parent = other_parent.as_ref().unwrap_or(&from_parent);
        renameat(&from_parent, &from_name, to_parent, &to_name)
            .map_err(|error| descriptor_error(to, error))
    }
    #[cfg(not(unix))]
    {
        validate_confined_absolute(root, from)?;
        validate_confined_absolute(root, to)?;
        fs::rename(from, to).at(to)
    }
}

/// [`confined_rename`] onto a name nothing has: whatever is there is refused, never replaced.
pub(super) fn confined_rename_new(root: &Path, from: &Path, to: &Path) -> Result<()> {
    let taken = || HarnessError::TargetChanged(to.to_path_buf());
    #[cfg(unix)]
    {
        let (from_parent, from_name, other_parent, to_name) =
            open_confined_parents(root, from, to)?;
        let to_parent = other_parent.as_ref().unwrap_or(&from_parent);
        match renameat_with(
            &from_parent,
            &from_name,
            to_parent,
            &to_name,
            RenameFlags::NOREPLACE,
        ) {
            Ok(()) => {
                sync_directory(to_parent, to)?;
                if from.parent() != to.parent() {
                    sync_directory(&from_parent, from)?;
                }
                return Ok(());
            }
            Err(rustix::io::Errno::EXIST) => return Err(taken()),
            // A filesystem without the flag gets a check and a plain rename below.
            Err(
                rustix::io::Errno::INVAL
                | rustix::io::Errno::NOTSUP
                | rustix::io::Errno::OPNOTSUPP
                | rustix::io::Errno::NOSYS,
            ) => {}
            Err(error) => return Err(descriptor_error(to, error)),
        }
    }
    if metadata_if_present(to)?.is_some() {
        return Err(taken());
    }
    confined_rename(root, from, to)
}

/// Atomically exchanges two confined entries. Returns `Ok(false)` when the platform or filesystem
/// cannot swap entries, so callers can fall back to a rename-based replacement.
pub(super) fn confined_exchange(root: &Path, left: &Path, right: &Path) -> Result<bool> {
    #[cfg(unix)]
    {
        let (left_parent, left_name) = open_confined_parent(root, left)?;
        let (right_parent, right_name) = open_confined_parent(root, right)?;
        match renameat_with(
            &left_parent,
            &left_name,
            &right_parent,
            &right_name,
            RenameFlags::EXCHANGE,
        ) {
            Ok(()) => {}
            Err(
                rustix::io::Errno::INVAL
                | rustix::io::Errno::NOTSUP
                | rustix::io::Errno::OPNOTSUPP
                | rustix::io::Errno::NOSYS,
            ) => return Ok(false),
            Err(error) => return Err(descriptor_error(right, error)),
        }
        sync_directory(&right_parent, right)?;
        if left.parent() != right.parent() {
            sync_directory(&left_parent, left)?;
        }
        Ok(true)
    }
    #[cfg(not(unix))]
    {
        let _ = (root, left, right);
        Ok(false)
    }
}

/// Creates a second name for a regular file without following a final symlink.
pub(super) fn confined_hard_link(root: &Path, from: &Path, to: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let (from_parent, from_name) = open_confined_parent(root, from)?;
        let (to_parent, to_name) = open_confined_parent(root, to)?;
        linkat(
            &from_parent,
            &from_name,
            &to_parent,
            &to_name,
            AtFlags::empty(),
        )
        .map_err(|error| descriptor_error(to, error))?;
        sync_directory(&to_parent, to)
    }
    #[cfg(not(unix))]
    {
        validate_confined_absolute(root, from)?;
        validate_confined_absolute(root, to)?;
        fs::hard_link(from, to).at(to)
    }
}

/// Creates one directory relative to its confined parent descriptor.
///
/// `mode` restricts the new directory (for example to the replaced artifact's mode); `None` keeps
/// the process umask default. An already-present real directory is accepted.
pub(super) fn confined_create_dir(root: &Path, path: &Path, mode: Option<u32>) -> Result<()> {
    #[cfg(unix)]
    {
        let (parent, name) = open_confined_parent(root, path)?;
        match mkdirat(&parent, &name, Mode::from_bits_truncate(0o777)) {
            Ok(()) => {}
            Err(rustix::io::Errno::EXIST) => {
                return match metadata_if_present(path)? {
                    Some(metadata) if metadata.file_type().is_symlink() => {
                        Err(HarnessError::SymbolicLink(path.to_path_buf()))
                    }
                    Some(metadata) if metadata.is_dir() => Ok(()),
                    _ => Err(HarnessError::NonDirectoryAncestor(path.to_path_buf())),
                };
            }
            Err(error) => return Err(descriptor_error(path, error)),
        }
        if let Some(mode) = mode {
            let directory = openat(&parent, &name, no_follow_directory_flags(), Mode::empty())
                .map_err(|error| descriptor_error(path, error))?;
            fchmod(&directory, raw_mode(mode)).map_err(|error| descriptor_error(path, error))?;
        }
        sync_directory(&parent, path)
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
        validate_confined_absolute(root, path)?;
        fs::create_dir(path).at(path)
    }
}

#[cfg(unix)]
pub(super) fn raw_mode(mode: u32) -> Mode {
    Mode::from_bits_truncate(rustix::fs::RawMode::try_from(mode & 0o777).unwrap_or(0o600))
}

pub(super) fn confined_unlink(root: &Path, path: &Path, directory: bool) -> Result<()> {
    #[cfg(unix)]
    {
        let (parent, name) = open_confined_parent(root, path)?;
        unlinkat(
            &parent,
            &name,
            if directory {
                AtFlags::REMOVEDIR
            } else {
                AtFlags::empty()
            },
        )
        .map_err(|error| descriptor_error(path, error))
    }
    #[cfg(not(unix))]
    {
        validate_confined_absolute(root, path)?;
        if directory {
            fs::remove_dir(path).at(path)
        } else {
            fs::remove_file(path).at(path)
        }
    }
}

pub(super) fn metadata_if_present(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(HarnessError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

pub(crate) fn validate_existing_ancestors(root: &Path, path: &Path) -> Result<()> {
    validate_confined_absolute(root, path)?;
    let relative = path
        .strip_prefix(root)
        .map_err(|_| HarnessError::PathEscapesRoot {
            root: root.to_path_buf(),
            path: path.to_path_buf(),
        })?;
    let mut cursor = root.to_path_buf();
    for component in relative.components() {
        cursor.push(component);
        let Some(metadata) = metadata_if_present(&cursor)? else {
            break;
        };
        if metadata.file_type().is_symlink() {
            return Err(HarnessError::SymbolicLink(cursor));
        }
        if cursor != path && !metadata.is_dir() {
            return Err(HarnessError::NonDirectoryAncestor(cursor));
        }
    }
    Ok(())
}

const MAX_PROJECT_LINK_HOPS: usize = 8;

/// The folder `folder` names below the Project root `project`, with every link on the way
/// followed, as a path under `project` that holds no link.
///
/// The walk starts at the canonical Project root and follows at most [`MAX_PROJECT_LINK_HOPS`]
/// links; every hop must stay under that root, so a committed `.claude/skills -> ../.agents/skills`
/// is followed and `.claude -> /elsewhere` (or one `..` too many, at any hop) is refused. Also
/// refused: a Project root that is itself a link, an ancestor that is not a folder, and anything
/// inside `.git`. A missing part ends the walk: delivery creates the rest without following links.
/// The answer is only good until the next change on disk: writes still open it by descriptor,
/// without following links.
pub(crate) fn resolve_project_folder(project: &Path, folder: &Path) -> Result<PathBuf> {
    validate_root(project)?;
    let escapes = || HarnessError::PathEscapesRoot {
        root: project.to_path_buf(),
        path: folder.to_path_buf(),
    };
    let relative = folder.strip_prefix(project).map_err(|_| escapes())?;
    let canonical = fs::canonicalize(project).at(project)?;
    let mut pending = std::collections::VecDeque::new();
    push_components(&mut pending, relative).ok_or_else(escapes)?;
    let mut resolved = PathBuf::new();
    let mut hops = 0;
    let mut missing = false;
    while let Some(name) = pending.pop_front() {
        let Some(name) = name else {
            if !resolved.pop() {
                return Err(escapes());
            }
            continue;
        };
        let next = resolved.join(&name);
        if missing {
            resolved = next;
            continue;
        }
        let physical = canonical.join(&next);
        match metadata_if_present(&physical)? {
            None => {
                missing = true;
                resolved = next;
            }
            Some(metadata) if metadata.file_type().is_symlink() => {
                hops += 1;
                if hops > MAX_PROJECT_LINK_HOPS {
                    return Err(HarnessError::TooManyLinks(project.join(&next)));
                }
                let link = fs::read_link(&physical).at(&physical)?;
                let mut target = std::collections::VecDeque::new();
                if link.is_absolute() {
                    let inside = link
                        .strip_prefix(&canonical)
                        .or_else(|_| link.strip_prefix(project))
                        .map_err(|_| escapes())?;
                    resolved = PathBuf::new();
                    push_components(&mut target, inside).ok_or_else(escapes)?;
                } else {
                    push_components(&mut target, &link).ok_or_else(escapes)?;
                }
                while let Some(component) = target.pop_back() {
                    pending.push_front(component);
                }
            }
            Some(metadata) if metadata.is_dir() => resolved = next,
            Some(_) => return Err(HarnessError::NonDirectoryAncestor(project.join(next))),
        }
    }
    if resolved
        .components()
        .any(|component| component.as_os_str() == ".git")
    {
        return Err(escapes());
    }
    Ok(project.join(resolved))
}

/// Queues `path`'s parts: a name as `Some`, `..` as `None`, `.` dropped. `None` for an
/// absolute part, which a relative path never holds.
fn push_components(
    queue: &mut std::collections::VecDeque<Option<std::ffi::OsString>>,
    path: &Path,
) -> Option<()> {
    for component in path.components() {
        match component {
            Component::Normal(name) => queue.push_back(Some(name.to_os_string())),
            Component::ParentDir => queue.push_back(None),
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(())
}

/// The folder a Target delivers into, as reached from its root: for a Project Target the
/// physical folder [`resolve_project_folder`] finds (a link that stays inside the Project is
/// followed), refused when it is another Harness's own folder of the same Project, reached
/// through a link (two Targets never deliver into one folder). A user Target's folder is
/// returned as it is (a user may link their own harness folder).
pub(crate) fn resolve_install_folder(
    target: &domain::installation::HarnessTarget,
    folder: &Path,
) -> Result<PathBuf> {
    if target.scope != domain::resource::Scope::Project {
        return Ok(folder.to_path_buf());
    }
    resolve_harness_folder(target.harness, Path::new(&target.root_path), folder)
}

pub(crate) fn resolve_harness_folder(
    harness: domain::harness::HarnessId,
    project: &Path,
    folder: &Path,
) -> Result<PathBuf> {
    let resolved = resolve_project_folder(project, folder)?;
    if resolved == folder {
        return Ok(resolved);
    }
    let shared = crate::inventory::supported_harnesses()
        .into_iter()
        .filter(|other| *other != harness)
        .flat_map(project_folders)
        .map(|relative| project.join(relative))
        .filter(|other| other != folder)
        .any(|other| {
            other == resolved
                || resolve_project_folder(project, &other).is_ok_and(|other| other == resolved)
        });
    if shared {
        return Err(HarnessError::SharedTargetFolder(folder.to_path_buf()));
    }
    Ok(resolved)
}

/// The Harness whose own folder of the Project at `project` the folder `folder` (one of
/// `harness`'s) leads to through a link that stays inside the Project, with that folder.
/// `None` when `folder` is reached through no link, or leads anywhere but another Harness's own
/// folder that is itself reached through no link: two folders linked to each other, or both to
/// a third folder, have no owner. A link that cannot be followed is an error.
pub(crate) fn project_folder_owner(
    harness: domain::harness::HarnessId,
    project: &Path,
    folder: &Path,
) -> Result<Option<(domain::harness::HarnessId, PathBuf)>> {
    let resolved = resolve_project_folder(project, folder)?;
    if resolved == folder {
        return Ok(None);
    }
    Ok(crate::inventory::supported_harnesses()
        .into_iter()
        .filter(|other| *other != harness)
        .flat_map(|other| {
            project_folders(other)
                .into_iter()
                .map(move |relative| (other, project.join(relative)))
        })
        .find(|(_, own)| {
            *own == resolved
                && resolve_project_folder(project, own).is_ok_and(|own| own == resolved)
        }))
}

pub(crate) fn project_kind_folder(
    harness: domain::harness::HarnessId,
    kind: domain::resource::ResourceKind,
) -> Option<PathBuf> {
    let adapter = crate::spec::spec(harness);
    let scope = domain::resource::Scope::Project;
    let path = match kind {
        domain::resource::ResourceKind::Skill => adapter.skill_path(scope, "x"),
        domain::resource::ResourceKind::Agent => adapter.agent_path(scope, "x"),
        domain::resource::ResourceKind::Command => adapter.command_path(scope, "x").0,
        domain::resource::ResourceKind::Instruction => return None,
    };
    adapter
        .supports_kind(kind)
        .then(|| Path::new(&path).parent().map(Path::to_path_buf))
        .flatten()
        .filter(|parent| !parent.as_os_str().is_empty())
}

fn project_folders(harness: domain::harness::HarnessId) -> Vec<PathBuf> {
    [
        domain::resource::ResourceKind::Skill,
        domain::resource::ResourceKind::Agent,
        domain::resource::ResourceKind::Command,
    ]
    .into_iter()
    .filter_map(|kind| project_kind_folder(harness, kind))
    .collect()
}

pub(crate) fn resolve_install_artifact(
    target: &domain::installation::HarnessTarget,
    artifact: &Path,
) -> Result<PathBuf> {
    if target.scope != domain::resource::Scope::Project {
        return Ok(artifact.to_path_buf());
    }
    let (Some(folder), Some(name)) = (artifact.parent(), artifact.file_name()) else {
        return Err(HarnessError::TargetShape(artifact.to_path_buf()));
    };
    Ok(resolve_install_folder(target, folder)?.join(name))
}

pub(crate) fn validate_unlinked_project_artifact(
    target: &domain::installation::HarnessTarget,
    artifact: &Path,
) -> Result<()> {
    if target.scope != domain::resource::Scope::Project {
        return Ok(());
    }
    let folder = artifact
        .parent()
        .ok_or_else(|| HarnessError::TargetShape(artifact.to_path_buf()))?;
    if resolve_project_folder(Path::new(&target.root_path), folder)? != folder {
        return Err(HarnessError::SymbolicLink(artifact.to_path_buf()));
    }
    Ok(())
}

pub(crate) fn ensure_parent_directories(root: &Path, destination: &Path) -> Result<()> {
    validate_existing_ancestors(root, destination)?;
    let parent = destination
        .parent()
        .ok_or_else(|| HarnessError::PathEscapesRoot {
            root: root.to_path_buf(),
            path: destination.to_path_buf(),
        })?;
    let relative = parent
        .strip_prefix(root)
        .map_err(|_| HarnessError::PathEscapesRoot {
            root: root.to_path_buf(),
            path: parent.to_path_buf(),
        })?;
    let mut cursor = root.to_path_buf();
    for component in relative.components() {
        cursor.push(component);
        match metadata_if_present(&cursor)? {
            Some(metadata) if metadata.file_type().is_symlink() => {
                return Err(HarnessError::SymbolicLink(cursor));
            }
            Some(metadata) if !metadata.is_dir() => {
                return Err(HarnessError::NonDirectoryAncestor(cursor));
            }
            Some(_) => {}
            None => confined_create_dir(root, &cursor, None)?,
        }
    }
    Ok(())
}

/// Replaces the regular file `path` (directly or deeper under `root`) with `bytes`.
///
/// The swap is atomic and never follows a link: the bytes go to a fixed sibling
/// (`.<name>.kitling-tmp`, mode `0644`, created exclusively and flushed, a leftover from an
/// interrupted write removed first), which is renamed over `path` once `still_expected` agrees,
/// narrowing the window in which someone else's change could be lost. A link or any other
/// non-file at `path`, or a linked folder on the way, is refused and nothing is written. Returns
/// whether it replaced the file (`false` when `still_expected` said no; the staged file is
/// removed then).
pub(crate) fn replace_file_atomically(
    root: &Path,
    path: &Path,
    bytes: &[u8],
    still_expected: impl FnOnce() -> bool,
) -> Result<bool> {
    replace_file_atomically_as(root, path, bytes, false, still_expected)
}

pub(crate) fn replace_file_atomically_as(
    root: &Path,
    path: &Path,
    bytes: &[u8],
    executable: bool,
    still_expected: impl FnOnce() -> bool,
) -> Result<bool> {
    validate_root(root)?;
    validate_existing_ancestors(root, path)?;
    if let Some(metadata) = metadata_if_present(path)?
        && !metadata.is_file()
    {
        return Err(HarnessError::TargetShape(path.to_path_buf()));
    }
    let name = path
        .file_name()
        .ok_or_else(|| HarnessError::TargetShape(path.to_path_buf()))?;
    let staged = path.with_file_name(format!(".{}.kitling-tmp", name.to_string_lossy()));
    if let Some(leftover) = metadata_if_present(&staged)? {
        if leftover.is_dir() {
            return Err(HarnessError::TargetShape(staged));
        }
        confined_unlink(root, &staged, false)?;
    }
    let file = crate::catalog::TargetArtifactFile {
        relative_path: name.to_string_lossy().into_owned(),
        target_relative_path: name.to_string_lossy().into_owned(),
        content: bytes.to_vec(),
        executable,
        media_type: "application/toml".to_owned(),
    };
    let replaced =
        super::artifact_files::write_new_file(root, &staged, &file, None).and_then(|()| {
            if still_expected() {
                confined_rename(root, &staged, path).map(|()| true)
            } else {
                Ok(false)
            }
        });
    if !matches!(replaced, Ok(true)) {
        let _ = confined_unlink(root, &staged, false);
    }
    replaced
}

/// Removes the regular file `path` under `root`, never through a link: a link or folder on the
/// way, or at `path`, is refused. A file already gone is not an error.
pub(crate) fn remove_confined_file(root: &Path, path: &Path) -> Result<()> {
    validate_root(root)?;
    validate_existing_ancestors(root, path)?;
    match metadata_if_present(path)? {
        None => Ok(()),
        Some(metadata) if metadata.is_file() => confined_unlink(root, path, false),
        Some(_) => Err(HarnessError::TargetShape(path.to_path_buf())),
    }
}

#[derive(Debug)]
pub(crate) enum RecordReadError {
    NotRegular,
    TooLarge,
    Unreadable(HarnessError),
}

impl RecordReadError {
    pub(crate) fn at(self, path: &Path) -> HarnessError {
        match self {
            Self::NotRegular | Self::TooLarge => HarnessError::TargetShape(path.to_path_buf()),
            Self::Unreadable(error) => error,
        }
    }
}

/// Reads a small regular file whole, never through a final link: `Ok(None)` when it is absent.
///
/// At most `max_bytes` are read, checked before and after reading. The one reader of record and
/// settings files (harness plugins and `.git/info/exclude`); callers check folders above it.
pub(crate) fn read_record(
    path: &Path,
    max_bytes: u64,
) -> std::result::Result<Option<Vec<u8>>, RecordReadError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(RecordReadError::Unreadable(HarnessError::Io {
                path: path.to_path_buf(),
                source,
            }));
        }
    };
    if !metadata.is_file() {
        return Err(RecordReadError::NotRegular);
    }
    if metadata.len() > max_bytes {
        return Err(RecordReadError::TooLarge);
    }
    let content = crate::discovery::bundle::read_bounded(path, max_bytes, metadata.len(), false)
        .map_err(|error| match error {
            HarnessError::SymbolicLink(_) | HarnessError::SpecialFile(_) => {
                RecordReadError::NotRegular
            }
            error => RecordReadError::Unreadable(error),
        })?;
    if u64::try_from(content.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(RecordReadError::TooLarge);
    }
    Ok(Some(content))
}
