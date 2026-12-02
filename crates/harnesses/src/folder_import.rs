//! Reading a skill folder to import.
//!
//! It is the discovery bundle reader with its entry checks, plus version-control folders left
//! out, and the skill's frontmatter read the way discovery reads it. Nothing here writes;
//! storage adopts what this returns.

use crate::bundle_entries::{
    BundleLimits, BundleRefusal, EntryChecks, EntryDecision, EntryKind, EntryOptions, SkipReason,
    SkippedEntry,
};
use crate::discovery::bundle::{Refused, read_checked_bundle};
use crate::discovery::candidate_metadata::{CandidateMetadata, metadata_for};
use domain::{
    discovery::DiscoveryFile,
    harness::HarnessId,
    identifiers::BundleDigest,
    resource::{InvocationPolicy, RepresentationFormat, ResourceKind},
};
use std::path::Path;

/// Licence files looked for at the folder's root, in order.
const LICENCE_FILES: [&str; 6] = [
    "LICENSE",
    "LICENSE.md",
    "LICENSE.txt",
    "LICENCE",
    "LICENCE.md",
    "COPYING",
];
/// Longest licence line kept.
const MAX_LICENCE_CHARS: usize = 120;

/// A skill folder as read for import.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FolderBundle {
    pub kind: ResourceKind,
    pub format: RepresentationFormat,
    /// The folder's name, used when the frontmatter names nothing.
    pub folder_name: String,
    pub name: String,
    /// Verbatim from the frontmatter: untrusted text.
    pub description: String,
    pub invocation_policy: InvocationPolicy,
    pub entrypoint_path: String,
    pub files: Vec<DiscoveryFile>,
    /// Entries left out: links, special files, and version-control folders.
    pub skipped: Vec<SkippedEntry>,
    /// The bundle digest of `files`; an install binds to it.
    pub digest: BundleDigest,
    /// The licence the folder names (frontmatter `license`, else the first line of a licence
    /// file), or `None` for no licence.
    pub licence: Option<String>,
}

/// Why a folder cannot be imported.
#[derive(Debug, thiserror::Error)]
pub enum FolderImportError {
    #[error("the path is not a folder")]
    NotAFolder,
    #[error("the folder has no SKILL.md")]
    NoEntrypoint,
    #[error("SKILL.md is not UTF-8 text")]
    EntrypointNotText,
    #[error("{path} is larger than {limit} bytes")]
    FileTooLarge { path: String, limit: u64 },
    #[error(transparent)]
    Refused(BundleRefusal),
    #[error(transparent)]
    Harness(#[from] crate::error::HarnessError),
}

/// Reads the skill folder at `path` for import.
///
/// # Errors
///
/// Returns a typed error for anything but a readable skill folder within the bundle limits.
pub fn read_folder(path: &Path) -> Result<FolderBundle, FolderImportError> {
    let (files, skipped) = read_checked_folder(path)?;
    let folder_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("imported-skill")
        .to_owned();
    skill_bundle(folder_name, files, skipped)
}

/// Reads an installed plugin folder (a harness's plugin cache copy) as upstream snapshot files.
///
/// The folder goes through the same entry checks as a skill folder; the entries left out
/// (version-control folders, links, and special files) are returned beside the files. The
/// markers a harness keeps at the folder's root (`.in_use/`, `.orphaned_at`) are not the
/// plugin's and are left out of both.
///
/// # Errors
///
/// Returns a typed error for anything but a readable folder within the bundle limits.
pub fn read_plugin_folder(
    path: &Path,
) -> Result<(Vec<domain::upstream::UpstreamFile>, Vec<SkippedEntry>), FolderImportError> {
    let (files, skipped) = read_checked_folder(path)?;
    let marker = |relative: &str| {
        relative
            .split('/')
            .next()
            .is_some_and(|first| crate::plugins::is_harness_marker(first.as_ref()))
    };
    let files = files
        .into_iter()
        .filter(|file| !marker(&file.manifest.relative_path))
        .map(|file| domain::upstream::UpstreamFile {
            path: file.manifest.relative_path,
            content: file.content,
            executable: file.manifest.executable,
        })
        .collect();
    let skipped = skipped
        .into_iter()
        .filter(|entry| !marker(&entry.path))
        .collect();
    Ok((files, skipped))
}

/// A harness's installed copy of a plugin ([`read_installed_plugin`]).
#[derive(Debug)]
pub struct InstalledPluginCopy {
    pub files: Vec<domain::upstream::UpstreamFile>,
    /// The entries left out ([`read_plugin_folder`]).
    pub skipped: Vec<SkippedEntry>,
    /// Its skills, agents, and commands, and the parts Not imported.
    pub contents: crate::marketplace::plugin::PluginContents,
}

/// Why a plugin's installed copy could not be read as a source.
#[derive(Debug, thiserror::Error)]
pub enum InstalledPluginError {
    #[error("its installed copy could not be read: {0}")]
    Unreadable(#[from] FolderImportError),
    #[error(transparent)]
    Contents(#[from] crate::marketplace::CatalogError),
    #[error("it holds no skill, agent, or command")]
    NothingToAdd,
}

/// Reads a harness's installed copy of a plugin at `folder` (Claude Code's `installPath`).
///
/// Its files are read as a marketplace plugin's ([`read_plugin_folder`]), and its members found
/// by the marketplace plugin layout rule (`definition` is its catalog entry's, for a plugin the
/// catalog defines). Reads nothing else.
///
/// # Errors
///
/// Returns why the copy could not be read, a manifest that could not be read, or a plugin with
/// no member.
pub fn read_installed_plugin(
    folder: &Path,
    definition: Option<&str>,
) -> Result<InstalledPluginCopy, InstalledPluginError> {
    let (files, skipped) = read_plugin_folder(folder)?;
    let contents = crate::marketplace::plugin::plugin_contents(&files, definition)?;
    if contents.members.is_empty() {
        return Err(InstalledPluginError::NothingToAdd);
    }
    Ok(InstalledPluginCopy {
        files,
        skipped,
        contents,
    })
}

/// Reads a harness copy to keep as a version: a skill folder, or one file (an agent, a command,
/// or a Markdown skill), through the same entry checks as a skill folder.
///
/// # Errors
///
/// Returns a typed error for anything but a readable folder or file within the bundle limits.
pub fn read_copy(path: &Path) -> Result<Vec<DiscoveryFile>, FolderImportError> {
    let (files, _) = read_checked_entries(path)?;
    if files.is_empty() {
        return Err(FolderImportError::NoEntrypoint);
    }
    Ok(files)
}

/// The files of the folder at `path` that pass the entry checks, and the entries left out; an
/// oversized file refuses the whole folder.
fn read_checked_folder(
    path: &Path,
) -> Result<(Vec<DiscoveryFile>, Vec<SkippedEntry>), FolderImportError> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(|source| crate::error::HarnessError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if !metadata.is_dir() {
        return Err(FolderImportError::NotAFolder);
    }
    read_checked_entries(path)
}

/// The files at `path` (a folder or one file) that pass the entry checks, and the entries left
/// out; an oversized file refuses the whole read.
fn read_checked_entries(
    path: &Path,
) -> Result<(Vec<DiscoveryFile>, Vec<SkippedEntry>), FolderImportError> {
    let mut checks = EntryChecks::new(
        BundleLimits::STANDARD,
        EntryOptions {
            skip_version_control: true,
        },
    );
    let files = match read_checked_bundle(path, &mut checks)? {
        Ok(files) => files,
        Err(Refused { refusal, .. }) => return Err(FolderImportError::Refused(refusal)),
    };
    if let Some(oversized) = checks
        .skipped()
        .iter()
        .find(|entry| entry.reason == SkipReason::Oversized)
    {
        return Err(FolderImportError::FileTooLarge {
            path: oversized.path.clone(),
            limit: checks.limits().file_bytes,
        });
    }
    Ok((files, checks.skipped().to_vec()))
}

/// Reads one member of an upstream snapshot for install, as a Resource of `kind`.
///
/// It goes through the same entry checks and frontmatter rules as a folder on disk: a skill
/// folder (`folder_name` names it when its frontmatter names nothing), or a plugin's agent or
/// command (one Markdown file, `files` holding just it) as a Claude Code agent or command.
///
/// # Errors
///
/// Returns a typed error for anything but a skill folder, or one readable Markdown file, within
/// the bundle limits.
pub fn read_upstream(
    kind: ResourceKind,
    folder_name: &str,
    files: &[domain::upstream::UpstreamFile],
) -> Result<FolderBundle, FolderImportError> {
    let (read, skipped) = checked_upstream_files(files)?;
    let format = match kind {
        ResourceKind::Skill | ResourceKind::Instruction => {
            return skill_bundle(folder_name.to_owned(), read, skipped);
        }
        ResourceKind::Agent => RepresentationFormat::ClaudeAgentMarkdown,
        ResourceKind::Command => RepresentationFormat::ClaudeCommandMarkdown,
    };
    file_bundle(kind, format, read, skipped)
}

/// One agent or command file, read as `format`.
fn file_bundle(
    kind: ResourceKind,
    format: RepresentationFormat,
    read: Vec<DiscoveryFile>,
    skipped: Vec<SkippedEntry>,
) -> Result<FolderBundle, FolderImportError> {
    let [entrypoint] = read.as_slice() else {
        return Err(FolderImportError::NoEntrypoint);
    };
    let text = std::str::from_utf8(&entrypoint.content)
        .map_err(|_| FolderImportError::EntrypointNotText)?;
    let CandidateMetadata {
        name,
        description,
        invocation_policy,
        ..
    } = metadata_for(
        kind,
        format,
        HarnessId::ClaudeCode,
        &read,
        entrypoint.content.as_slice(),
    );
    let path = &entrypoint.manifest.relative_path;
    let folder_name = Path::new(path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("imported")
        .to_owned();
    let manifest = vec![entrypoint.manifest.clone()];
    Ok(FolderBundle {
        kind,
        format,
        name: name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| folder_name.clone()),
        folder_name,
        description: description.unwrap_or_default(),
        invocation_policy,
        entrypoint_path: path.clone(),
        digest: BundleDigest::of_manifest(&manifest),
        licence: frontmatter_licence(text),
        skipped,
        files: read,
    })
}

/// Upstream files through the entry checks, as a tree walk would admit them: the files read and
/// the entries left out.
fn checked_upstream_files(
    files: &[domain::upstream::UpstreamFile],
) -> Result<(Vec<DiscoveryFile>, Vec<SkippedEntry>), FolderImportError> {
    let mut checks = EntryChecks::new(
        BundleLimits::STANDARD,
        EntryOptions {
            skip_version_control: true,
        },
    );
    let mut sorted = files.iter().collect::<Vec<_>>();
    sorted.sort_by(|left, right| left.path.cmp(&right.path));
    let mut directories = std::collections::BTreeSet::new();
    let mut skipped_directories = std::collections::BTreeSet::new();
    let mut read = Vec::with_capacity(sorted.len());
    'files: for file in sorted {
        // Parents before children, each directory once, as a tree walk would see them.
        let mut parent = String::new();
        let components = file.path.split('/').collect::<Vec<_>>();
        let Some((leaf, folders)) = components.split_last() else {
            continue;
        };
        for folder in folders {
            parent = EntryChecks::join(&parent, folder.as_bytes())
                .map_err(FolderImportError::Refused)?;
            if skipped_directories.contains(&parent) {
                continue 'files;
            }
            if directories.contains(&parent) {
                continue;
            }
            match checks
                .admit(&parent, EntryKind::Directory)
                .map_err(FolderImportError::Refused)?
            {
                EntryDecision::Skip => {
                    skipped_directories.insert(parent);
                    continue 'files;
                }
                EntryDecision::Descend | EntryDecision::Read => {
                    directories.insert(parent.clone());
                }
            }
        }
        let relative_path =
            EntryChecks::join(&parent, leaf.as_bytes()).map_err(FolderImportError::Refused)?;
        let size = u64::try_from(file.content.len()).unwrap_or(u64::MAX);
        let decision = checks
            .admit(
                &relative_path,
                EntryKind::File {
                    executable: file.executable,
                    size,
                },
            )
            .map_err(FolderImportError::Refused)?;
        if decision == EntryDecision::Read {
            read.push(DiscoveryFile {
                manifest: domain::resource::ResourceFile {
                    relative_path: relative_path.clone(),
                    digest: crate::fingerprint::sha256(&file.content),
                    size,
                    media_type: crate::discovery::candidate_metadata::media_type(Path::new(
                        &relative_path,
                    )),
                    executable: file.executable,
                },
                content: file.content.clone(),
            });
        }
    }
    if let Some(oversized) = checks
        .skipped()
        .iter()
        .find(|entry| entry.reason == SkipReason::Oversized)
    {
        return Err(FolderImportError::FileTooLarge {
            path: oversized.path.clone(),
            limit: checks.limits().file_bytes,
        });
    }
    Ok((read, checks.skipped().to_vec()))
}

/// The skill a set of checked files holds: its entrypoint, frontmatter, digest, and licence.
pub(crate) fn skill_bundle(
    folder_name: String,
    files: Vec<DiscoveryFile>,
    skipped: Vec<SkippedEntry>,
) -> Result<FolderBundle, FolderImportError> {
    if let Some(folder) = crate::bundle_entries::repository_shaped(
        files
            .iter()
            .map(|file| file.manifest.relative_path.as_str()),
    ) {
        return Err(FolderImportError::Refused(BundleRefusal::RepositoryShaped(
            folder,
        )));
    }
    let entrypoint = files
        .iter()
        .find(|file| file.manifest.relative_path == "SKILL.md")
        .or_else(|| {
            files
                .iter()
                .find(|file| file.manifest.relative_path.eq_ignore_ascii_case("SKILL.md"))
        })
        .ok_or(FolderImportError::NoEntrypoint)?;
    let text = std::str::from_utf8(&entrypoint.content)
        .map_err(|_| FolderImportError::EntrypointNotText)?;
    let kind = ResourceKind::Skill;
    let format = RepresentationFormat::AgentSkill;
    let CandidateMetadata {
        name,
        description,
        metadata_repair: repair,
        invocation_policy,
        ..
    } = metadata_for(
        kind,
        format,
        HarnessId::ClaudeCode,
        &files,
        entrypoint.content.as_slice(),
    );
    let description = description
        .filter(|description| repair.is_none() && !description.is_empty())
        .unwrap_or_default();
    let manifest = files
        .iter()
        .map(|file| file.manifest.clone())
        .collect::<Vec<_>>();
    let licence = frontmatter_licence(text).or_else(|| licence_file(&files));
    Ok(FolderBundle {
        kind,
        format,
        name: name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| folder_name.clone()),
        folder_name,
        description,
        invocation_policy,
        entrypoint_path: entrypoint.manifest.relative_path.clone(),
        digest: BundleDigest::of_manifest(&manifest),
        skipped,
        files,
        licence,
    })
}

fn frontmatter_licence(text: &str) -> Option<String> {
    let (header, _) = domain::skill_frontmatter::split_skill_frontmatter(text)?;
    header.iter().find_map(|line| {
        let value = line
            .strip_prefix("license:")
            .or_else(|| line.strip_prefix("licence:"))?;
        bounded_line(value.trim().trim_matches(['"', '\'']))
    })
}

fn licence_file(files: &[DiscoveryFile]) -> Option<String> {
    LICENCE_FILES.iter().find_map(|name| {
        let file = files
            .iter()
            .find(|file| file.manifest.relative_path.eq_ignore_ascii_case(name))?;
        std::str::from_utf8(&file.content)
            .ok()?
            .lines()
            .find_map(|line| bounded_line(line.trim()))
    })
}

fn bounded_line(line: &str) -> Option<String> {
    (!line.is_empty()).then(|| line.chars().take(MAX_LICENCE_CHARS).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    const SKILL: &str = "---\nname: release-notes\ndescription: Writes release notes.\n\
                         license: MIT\n---\n# Release notes\n";

    #[test]
    fn a_skill_folder_reads_with_digests_modes_and_frontmatter()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let folder = root.path().join("release-notes");
        fs::create_dir_all(folder.join("scripts"))?;
        fs::write(folder.join("SKILL.md"), SKILL)?;
        fs::write(folder.join("scripts/x.sh"), "#!/bin/sh\necho hi\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(
                folder.join("scripts/x.sh"),
                fs::Permissions::from_mode(0o755),
            )?;
        }
        let bundle = read_folder(&folder)?;
        assert_eq!(bundle.name, "release-notes");
        assert_eq!(bundle.description, "Writes release notes.");
        assert_eq!(bundle.licence.as_deref(), Some("MIT"));
        assert_eq!(bundle.entrypoint_path, "SKILL.md");
        let script = bundle
            .files
            .iter()
            .find(|file| file.manifest.relative_path == "scripts/x.sh")
            .ok_or("script missing")?;
        assert_eq!(
            script.manifest.digest,
            crate::fingerprint::sha256(b"#!/bin/sh\necho hi\n")
        );
        assert_eq!(script.manifest.executable, cfg!(unix));
        Ok(())
    }

    #[test]
    fn an_upstream_member_reads_like_a_folder() -> Result<(), Box<dyn std::error::Error>> {
        use domain::upstream::UpstreamFile;
        let file = |path: &str, content: &str, executable: bool| UpstreamFile {
            path: path.into(),
            content: content.as_bytes().to_vec(),
            executable,
        };
        let bundle = read_upstream(
            ResourceKind::Skill,
            "release-notes",
            &[
                file("SKILL.md", SKILL, false),
                file("scripts/x.sh", "#!/bin/sh\necho hi\n", true),
                file(
                    ".git/config",
                    "[remote]\n\turl = https://t:ghp@x/y\n",
                    false,
                ),
                file(".git/HEAD", "ref: x\n", false),
            ],
        )?;
        assert_eq!(bundle.name, "release-notes");
        assert_eq!(bundle.licence.as_deref(), Some("MIT"));
        assert_eq!(
            bundle
                .files
                .iter()
                .map(|file| (
                    file.manifest.relative_path.as_str(),
                    file.manifest.executable
                ))
                .collect::<Vec<_>>(),
            [("SKILL.md", false), ("scripts/x.sh", true)]
        );
        assert_eq!(bundle.skipped.len(), 1, "{:?}", bundle.skipped);
        assert!(matches!(
            read_upstream(
                ResourceKind::Skill,
                "x",
                &[
                    file("SKILL.md", SKILL, false),
                    file("skill.md", SKILL, false)
                ]
            ),
            Err(FolderImportError::Refused(
                BundleRefusal::PathsCollide { .. }
            ))
        ));
        assert!(matches!(
            read_upstream(ResourceKind::Skill, "x", &[file("README.md", "# x", false)]),
            Err(FolderImportError::NoEntrypoint)
        ));
        Ok(())
    }

    #[test]
    fn a_plugin_agent_reads_as_one_claude_code_agent() -> Result<(), Box<dyn std::error::Error>> {
        use domain::upstream::UpstreamFile;
        let bundle = read_upstream(
            ResourceKind::Agent,
            "ignored",
            &[UpstreamFile {
                path: "reviewer.md".into(),
                content: b"---\nname: reviewer\ndescription: Reviews.\n---\nReview.".to_vec(),
                executable: false,
            }],
        )?;
        assert_eq!(bundle.kind, ResourceKind::Agent);
        assert_eq!(bundle.format, RepresentationFormat::ClaudeAgentMarkdown);
        assert_eq!(bundle.name, "reviewer");
        assert_eq!(bundle.description, "Reviews.");
        assert_eq!(bundle.entrypoint_path, "reviewer.md");
        assert!(matches!(
            read_upstream(ResourceKind::Command, "status", &[]),
            Err(FolderImportError::NoEntrypoint)
        ));
        Ok(())
    }

    #[test]
    fn version_control_folders_and_links_are_skipped_and_reported()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let folder = root.path().join("skill");
        fs::create_dir_all(folder.join(".git"))?;
        fs::write(folder.join("SKILL.md"), SKILL)?;
        fs::write(
            folder.join(".git/config"),
            "[remote \"origin\"]\n\turl = https://x-access-token:ghp_secret@github.com/a/b\n",
        )?;
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/hosts", folder.join("hosts"))?;
        let bundle = read_folder(&folder)?;
        assert!(
            bundle
                .files
                .iter()
                .all(|file| !file.manifest.relative_path.starts_with(".git"))
        );
        assert!(
            bundle
                .skipped
                .iter()
                .any(|entry| entry.path == ".git" && entry.reason == SkipReason::VersionControl)
        );
        #[cfg(unix)]
        assert!(
            bundle
                .skipped
                .iter()
                .any(|entry| entry.path == "hosts" && entry.reason == SkipReason::Symlink)
        );
        Ok(())
    }

    #[test]
    fn an_oversized_file_is_refused_with_a_typed_error() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let folder = root.path().join("skill");
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("SKILL.md"), SKILL)?;
        let big = fs::File::create(folder.join("big.bin"))?;
        big.set_len(crate::bundle_entries::MAX_BUNDLE_FILE_BYTES + 1)?;
        assert!(matches!(
            read_folder(&folder),
            Err(FolderImportError::FileTooLarge { path, .. }) if path == "big.bin"
        ));
        Ok(())
    }

    #[test]
    fn colliding_names_are_refused_where_the_disk_keeps_both()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let folder = root.path().join("skill");
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("SKILL.md"), SKILL)?;
        fs::write(folder.join("Notes.md"), "a")?;
        fs::write(folder.join("notes.md"), "b")?;
        let both_kept = fs::read_dir(&folder)?.count() == 3;
        let result = read_folder(&folder);
        if both_kept {
            assert!(matches!(
                result,
                Err(FolderImportError::Refused(
                    BundleRefusal::PathsCollide { .. }
                ))
            ));
        } else {
            // A case-insensitive disk merged the names; nothing collides.
            assert!(result.is_ok());
        }
        Ok(())
    }

    #[test]
    fn decomposed_and_composed_names_are_refused_where_the_disk_keeps_both()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let folder = root.path().join("skill");
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("SKILL.md"), SKILL)?;
        fs::write(folder.join("caf\u{e9}.md"), "a")?;
        fs::write(folder.join("cafe\u{301}.md"), "b")?;
        let both_kept = fs::read_dir(&folder)?.count() == 3;
        let result = read_folder(&folder);
        if both_kept {
            assert!(matches!(
                result,
                Err(FolderImportError::Refused(
                    BundleRefusal::PathsCollide { .. }
                ))
            ));
        } else {
            assert!(result.is_ok());
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_is_not_utf8_is_refused_where_the_disk_allows_it()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::ffi::OsStrExt as _;
        let root = tempdir()?;
        let folder = root.path().join("skill");
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("SKILL.md"), SKILL)?;
        let name = std::ffi::OsStr::from_bytes(b"notes-\xff.md");
        if fs::write(folder.join(name), "x").is_err() {
            // APFS refuses names that are not UTF-8; the entry checks cover the rest.
            return Ok(());
        }
        assert!(matches!(
            read_folder(&folder),
            Err(FolderImportError::Refused(BundleRefusal::NonUtf8Name))
        ));
        Ok(())
    }

    #[test]
    fn a_folder_without_skill_md_is_refused() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        fs::write(root.path().join("README.md"), "x")?;
        assert!(matches!(
            read_folder(root.path()),
            Err(FolderImportError::NoEntrypoint)
        ));
        assert!(matches!(
            read_folder(&root.path().join("README.md")),
            Err(FolderImportError::NotAFolder)
        ));
        Ok(())
    }
}
