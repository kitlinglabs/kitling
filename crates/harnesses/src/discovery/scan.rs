//! Per-harness user/project scanning of native layouts, instruction files, skill trees, and flat directories.

use super::DiscoveryReuse;
use super::candidate_metadata::read_candidate;
use crate::error::{HarnessError, IoContext as _, Result};
use crate::inventory::HarnessEnvironment;
use crate::spec::{policy::shared::DiscoveryLayout, spec};
use domain::{
    discovery::{DiscoveryCandidate, DiscoveryDiagnostic, DiscoveryDiagnosticKind},
    harness::HarnessId,
    resource::{RepresentationFormat, ResourceKind, Scope},
};
use std::{fs, path::Path};

/// Where discovered candidates come from: one Harness, scope, and optional Project.
#[derive(Clone, Copy)]
pub(super) struct ScanOrigin<'a> {
    pub(super) harness: HarnessId,
    pub(super) scope: Scope,
    pub(super) project_id: Option<&'a str>,
    /// A Project's root: its harness folders are read where they lead from here, and only
    /// through links that stay inside it, so a cloned repository cannot point discovery at
    /// files elsewhere.
    pub(super) project_root: Option<&'a Path>,
}

impl ScanOrigin<'_> {
    /// The folder to read for `root`, if it may be read: `root` itself for user scope; for a
    /// Project the folder it leads to through links that stay inside the Project, as delivery
    /// resolves it (`None` for one that escapes, or leads into another harness's folder).
    fn reaches(&self, root: &Path) -> Option<std::path::PathBuf> {
        self.project_root.map_or_else(
            || Some(root.to_path_buf()),
            |project| {
                crate::filesystem::confinement::resolve_harness_folder(self.harness, project, root)
                    .ok()
            },
        )
    }
}

/// The accumulators one discovery scan threads through every layout walk.
struct ScanSink<'s, 'r> {
    reuse: &'s mut DiscoveryReuse<'r>,
    candidates: &'s mut Vec<DiscoveryCandidate>,
    diagnostics: &'s mut Vec<DiscoveryDiagnostic>,
}

impl ScanSink<'_, '_> {
    /// Reads one bundle and records it as a candidate when it yields one. A bundle that can't be
    /// read (it changed mid-read, or a folder in it may not be listed) is reported at its path
    /// and the scan goes on.
    fn read(
        &mut self,
        bundle_root: &Path,
        entrypoint: &Path,
        origin: ScanOrigin<'_>,
        kind: ResourceKind,
        format: RepresentationFormat,
    ) {
        let diagnostics_start = self.diagnostics.len();
        match read_candidate(
            self.reuse,
            bundle_root,
            entrypoint,
            origin,
            kind,
            format,
            self.diagnostics,
        ) {
            Ok(Some(candidate)) => self.candidates.push(candidate),
            Ok(None) => {}
            Err(error) => {
                // What the failed read reported about its entries describes no observation.
                self.diagnostics.truncate(diagnostics_start);
                self.unreadable(bundle_root, origin, &error);
            }
        }
    }

    /// Reports `path`, a bundle or folder that couldn't be read, and keeps what was last read at
    /// or below it, blocked, so its Resources don't read as removed.
    fn unreadable(&mut self, path: &Path, origin: ScanOrigin<'_>, error: &HarnessError) {
        // The diagnostic is logged by whoever reports the scan, once while it lasts.
        tracing::debug!(
            harness = %crate::spec::display_name(origin.harness),
            path = %path.display(),
            %error,
            "discovery could not read a bundle"
        );
        self.diagnostics
            .push(DiscoveryDiagnostic::new(DiscoveryDiagnosticKind::UnreadableBundle).at(path));
        // A folder whose listing failed part-way already yielded some of its bundles.
        let retained = self.reuse.retained_under(path, &origin);
        for candidate in retained {
            let seen = self.candidates.iter().any(|existing| {
                existing.item.locations.iter().any(|location| {
                    candidate.item.locations.first().is_some_and(|retained| {
                        location.logical_path == retained.logical_path
                            && location.harness == retained.harness
                            && location.scope == retained.scope
                            && location.project_id == retained.project_id
                    })
                })
            });
            if !seen {
                self.candidates.push(candidate);
            }
        }
    }
}

/// How deep below its logical root a skill tree is walked. Skills sit one or two folders down
/// (`skills/<name>`, `skills/<group>/<name>`); the cap only stops a runaway walk.
pub(super) const MAX_SKILL_TREE_DEPTH: usize = 6;

/// Folders a skill tree walk never enters: version control and installed packages hold no
/// Skills, and can hold many thousands of entries.
fn never_walked(name: &std::ffi::OsStr) -> bool {
    crate::bundle_entries::is_version_control(name) || name == "node_modules"
}

/// How a skill tree is walked below its logical root.
#[derive(Clone, Copy)]
struct SkillTreeWalk<'a> {
    logical_root: &'a Path,
    direct_child_only: bool,
    /// Top-level `*.md` files are Skills without limiting the walk's depth.
    root_markdown: bool,
    skip_system_skills: bool,
    /// Folders a harness manages itself; never walked, so nothing in them is adopted.
    managed: &'a crate::inventory::HarnessManagedFolders,
}

/// One flat directory of single-file resources of a kind.
struct FlatDir<'a> {
    root: &'a Path,
    kind: ResourceKind,
    format: RepresentationFormat,
    extension: &'a str,
}

pub(super) fn scan_user_harness(
    reuse: &mut DiscoveryReuse<'_>,
    candidates: &mut Vec<DiscoveryCandidate>,
    diagnostics: &mut Vec<DiscoveryDiagnostic>,
    environment: &HarnessEnvironment,
    harness: HarnessId,
    root: &Path,
) -> Result<()> {
    if !root.is_dir() {
        return Ok(());
    }
    // A folder Kitling may not list would otherwise read as empty, and the check would pass
    // without having seen anything in it.
    fs::read_dir(root).at(root)?;
    let layout = spec(harness).user_layout(environment, root);
    let origin = ScanOrigin {
        harness,
        scope: Scope::User,
        project_id: None,
        project_root: None,
    };
    let managed = environment.harness_managed_folders();
    let diagnostics_start = diagnostics.len();
    let result = scan_layout(
        &mut ScanSink {
            reuse,
            candidates,
            diagnostics,
        },
        origin,
        &layout,
        &managed,
    );
    attribute_diagnostics(&mut diagnostics[diagnostics_start..], harness);
    result
}

pub(super) fn scan_project_harness(
    reuse: &mut DiscoveryReuse<'_>,
    candidates: &mut Vec<DiscoveryCandidate>,
    diagnostics: &mut Vec<DiscoveryDiagnostic>,
    harness: HarnessId,
    project_root: &Path,
    project_id: &str,
) -> Result<()> {
    let origin = ScanOrigin {
        harness,
        scope: Scope::Project,
        project_id: Some(project_id),
        project_root: Some(project_root),
    };
    let diagnostics_start = diagnostics.len();
    let mut sink = ScanSink {
        reuse,
        candidates,
        diagnostics,
    };
    // Harness-managed folders are user folders; a Project has none.
    let managed = crate::inventory::HarnessManagedFolders::default();
    let result = spec(harness)
        .project_layouts(project_root)
        .iter()
        .try_for_each(|layout| scan_layout(&mut sink, origin, layout, &managed));
    attribute_diagnostics(&mut diagnostics[diagnostics_start..], harness);
    result
}

/// Bundle readers do not know their Harness; the scan that called them does.
fn attribute_diagnostics(diagnostics: &mut [DiscoveryDiagnostic], harness: HarnessId) {
    for diagnostic in diagnostics {
        diagnostic.harness.get_or_insert(harness);
    }
}

fn scan_layout(
    sink: &mut ScanSink<'_, '_>,
    origin: ScanOrigin<'_>,
    layout: &DiscoveryLayout,
    managed: &crate::inventory::HarnessManagedFolders,
) -> Result<()> {
    let mut skill_roots = vec![layout.skill_root.clone()];
    skill_roots.extend(layout.additional_skill_roots.iter().cloned());
    for (index, skill_root) in skill_roots
        .iter()
        .enumerate()
        .filter_map(|(index, root)| origin.reaches(root).map(|root| (index, root)))
    {
        let walk = SkillTreeWalk {
            logical_root: &skill_root,
            direct_child_only: layout.direct_child_skills,
            // Only the primary root: an additional root such as `.agents/skills` ignores them.
            root_markdown: layout.root_markdown_skills && index == 0,
            skip_system_skills: layout.skip_system_skills,
            managed,
        };
        scan_skill_tree(sink, &skill_root, origin, walk, 0)?;
    }
    if layout.scan_agents
        && let Some(agent_root) = origin.reaches(&layout.agent_root)
    {
        let agents = FlatDir {
            root: &agent_root,
            kind: ResourceKind::Agent,
            format: layout.agent_format,
            extension: &layout.agent_extension,
        };
        scan_flat_dir(sink, origin, &agents)?;
    }
    if layout.scan_commands
        && let Some(command_root) = origin.reaches(&layout.command_root)
    {
        let commands = FlatDir {
            root: &command_root,
            kind: ResourceKind::Command,
            format: layout.command_format,
            extension: &layout.command_extension,
        };
        scan_flat_dir(sink, origin, &commands)?;
    }
    scan_instruction_files(sink, origin, layout);
    Ok(())
}

fn scan_instruction_files(
    sink: &mut ScanSink<'_, '_>,
    origin: ScanOrigin<'_>,
    layout: &DiscoveryLayout,
) {
    for root in layout
        .instruction_roots
        .iter()
        .filter_map(|root| origin.reaches(root))
    {
        for name in &layout.instruction_files {
            let path = root.join(name);
            if !path.is_file() {
                continue;
            }
            sink.read(
                &path,
                &path,
                origin,
                ResourceKind::Instruction,
                RepresentationFormat::PortableMarkdown,
            );
            if layout.first_instruction_file_only {
                break;
            }
        }
    }
}

/// Walks the skill folder `root`, `depth` folders below the walk's logical root. Only listing
/// `root` itself fails the walk; an entry or nested folder that can't be read is reported at its
/// path and the rest is still scanned.
fn scan_skill_tree(
    sink: &mut ScanSink<'_, '_>,
    root: &Path,
    origin: ScanOrigin<'_>,
    walk: SkillTreeWalk<'_>,
    depth: usize,
) -> Result<()> {
    if !root.is_dir() {
        return Ok(());
    }
    let logical_root = walk.logical_root;
    let entries = fs::read_dir(root).at(root)?;
    sink.reuse.surface_directories_scanned += 1;
    for entry in entries {
        let entry = match entry.at(root) {
            Ok(entry) => entry,
            Err(error) => {
                sink.unreadable(root, origin, &error);
                break;
            }
        };
        sink.reuse.surface_entries_inspected += 1;
        let path = entry.path();
        if crate::filesystem::journal::is_transaction_sidecar(&path)
            || walk.managed.is_folder(&path)
        {
            continue;
        }
        if walk.skip_system_skills
            && root == logical_root
            && path.file_name().and_then(|name| name.to_str()) == Some(".system")
        {
            continue;
        }
        let file_type = match entry.file_type().at(&path) {
            Ok(file_type) => file_type,
            Err(error) => {
                sink.unreadable(&path, origin, &error);
                continue;
            }
        };
        if file_type.is_symlink() {
            read_linked_skill(sink, &path, origin);
            continue;
        }
        if file_type.is_dir() {
            if (walk.direct_child_only && root != logical_root) || never_walked(&entry.file_name())
            {
                continue;
            }
            match has_regular_skill_entrypoint(&path) {
                Ok(true) => {
                    let entrypoint = path.join("SKILL.md");
                    sink.read(
                        &path,
                        &entrypoint,
                        origin,
                        ResourceKind::Skill,
                        RepresentationFormat::AgentSkill,
                    );
                }
                Ok(false) if depth < MAX_SKILL_TREE_DEPTH => {
                    if let Err(error) = scan_skill_tree(sink, &path, origin, walk, depth + 1) {
                        sink.unreadable(&path, origin, &error);
                    }
                }
                Ok(false) => tracing::debug!(
                    path = %path.display(),
                    "discovery stopped at the skill tree depth limit"
                ),
                Err(error) => sink.unreadable(&path, origin, &error),
            }
        } else if (walk.direct_child_only || walk.root_markdown)
            && root == logical_root
            && file_type.is_file()
            && path.extension().and_then(|value| value.to_str()) == Some("md")
        {
            sink.read(
                &path,
                &path,
                origin,
                ResourceKind::Skill,
                RepresentationFormat::AgentSkill,
            );
        } else if file_type.is_file()
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("SKILL.md"))
        {
            let bundle_root = path.parent().unwrap_or(root);
            sink.read(
                bundle_root,
                &path,
                origin,
                ResourceKind::Skill,
                RepresentationFormat::AgentSkill,
            );
        }
    }
    Ok(())
}

/// Reads the skill-tree entry `path`, a link: a Skill only when it leads to a folder whose
/// `SKILL.md` is a regular file.
fn read_linked_skill(sink: &mut ScanSink<'_, '_>, path: &Path, origin: ScanOrigin<'_>) {
    let Some(target_metadata) = followed_symlink_metadata(path, sink.diagnostics) else {
        return;
    };
    let entrypoint = path.join("SKILL.md");
    let entrypoint_is_regular = fs::symlink_metadata(&entrypoint)
        .is_ok_and(|metadata| metadata.is_file() && !metadata.file_type().is_symlink());
    if !target_metadata.is_dir() || !entrypoint_is_regular {
        sink.diagnostics.push(
            DiscoveryDiagnostic::new(DiscoveryDiagnosticKind::SymlinkNotSkillBundle).at(path),
        );
        return;
    }
    sink.read(
        path,
        &entrypoint,
        origin,
        ResourceKind::Skill,
        RepresentationFormat::AgentSkill,
    );
}

fn has_regular_skill_entrypoint(path: &Path) -> Result<bool> {
    let entrypoint = path.join("SKILL.md");
    match fs::symlink_metadata(&entrypoint) {
        Ok(metadata) => Ok(metadata.is_file() && !metadata.file_type().is_symlink()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(HarnessError::Io {
            path: entrypoint,
            source,
        }),
    }
}

/// Reads the flat folder `dir`. Only listing the folder itself fails; an entry that can't be read
/// is reported at its path and the rest is still scanned.
fn scan_flat_dir(
    sink: &mut ScanSink<'_, '_>,
    origin: ScanOrigin<'_>,
    dir: &FlatDir<'_>,
) -> Result<()> {
    let root = dir.root;
    if !root.is_dir() {
        return Ok(());
    }
    let entries = fs::read_dir(root).at(root)?;
    sink.reuse.surface_directories_scanned += 1;
    for entry in entries {
        let entry = match entry.at(root) {
            Ok(entry) => entry,
            Err(error) => {
                sink.unreadable(root, origin, &error);
                break;
            }
        };
        sink.reuse.surface_entries_inspected += 1;
        let path = entry.path();
        if crate::filesystem::journal::is_transaction_sidecar(&path) {
            continue;
        }
        let is_file = match entry.file_type().at(&path) {
            Ok(file_type) if file_type.is_symlink() => {
                let Some(target_metadata) = followed_symlink_metadata(&path, sink.diagnostics)
                else {
                    continue;
                };
                target_metadata.is_file()
            }
            Ok(file_type) => file_type.is_file(),
            Err(error) => {
                sink.unreadable(&path, origin, &error);
                continue;
            }
        };
        if !is_file || path.extension().and_then(|value| value.to_str()) != Some(dir.extension) {
            continue;
        }
        sink.read(&path, &path, origin, dir.kind, dir.format);
    }
    Ok(())
}

pub(super) fn followed_symlink_metadata(
    path: &Path,
    diagnostics: &mut Vec<DiscoveryDiagnostic>,
) -> Option<fs::Metadata> {
    fs::metadata(path).map_or_else(
        |error| {
            tracing::debug!(
                path = %path.display(),
                error = %error,
                error_kind = ?error.kind(),
                os_error = error.raw_os_error(),
                "discovery could not follow symbolic link"
            );
            diagnostics
                .push(DiscoveryDiagnostic::new(DiscoveryDiagnosticKind::BrokenSymlink).at(path));
            None
        },
        Some,
    )
}
