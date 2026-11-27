//! Harness plugins (sources plan, Phase 8): which installed plugins are enabled where.
//!
//! It reads the skills they provide, so Kitling does not deliver a second copy of a skill a
//! plugin already loads. Which Targets that covers is decided in `engine::plugin_provision`;
//! this module only reads the plain inventory.
//!
//! Each harness names a reader in its spec ([`PluginsSpec`]): [`claude`] for Claude Code's
//! install records, `enabledPlugins`, and managed settings, [`codex`] for Codex's plugin cache
//! and `config.toml`. Formats, sources, and the date they were checked are in
//! `harness-compatibility.md`.
//!
//! Every reader fails closed. A record or settings file that is missing, larger than
//! [`MAX_RECORD_BYTES`], a symlink (or below a symlinked folder), or in a format the reader does
//! not know yields no plugin, so a Target is never treated as provided by a plugin on a guess;
//! nothing here ever skips or deletes a file by itself. A plugin folder a record names is read
//! only when it lies below the harness's plugin cache (itself a real folder), every folder on
//! the way is a real folder, and its entries, listed without reading a byte, pass the bundle
//! entry checks with nothing left out but version-control folders. Its skills are found by the
//! marketplace plugin layout rule ([`crate::marketplace::plugin::skill_members`]), the same rule
//! a marketplace source uses, from the file list and the manifest alone; then only each skill's
//! own folder is read, through the bounded, no-follow bundle reader, and digested once.
//!
//! A project's settings may come from a cloned repository, so only trusted Projects' settings
//! are read (the caller passes those), a project enablement counts only for a plugin the user's
//! own records install for that Project (or for every Project), and a project Target matches
//! only a skill with the same bytes. A trusted Project's `false`, or settings Kitling cannot
//! read, keep the user Target from counting as provided.
//!
//! [`read_plugins`] reads records at an observation; the inventory it found is kept by the
//! caller (`storage`'s plugin cache, next to the source inventory), whose snapshot reads
//! nothing, so delivery decisions never touch a record. An observation whose files and plugin
//! folders all keep their `(path, size, mtime, inode)` reads nothing either.

mod claude;
mod codex;

use crate::bundle_entries::{
    BundleLimits, EntryChecks, EntryDecision, EntryKind, EntryOptions, SkipReason,
};
use crate::inventory::HarnessEnvironment;
use crate::spec::{PluginsSpec, spec};
use domain::{
    harness::HarnessId, identifiers::BundleDigest, library::Project, upstream::UpstreamFile,
};
use engine::marketplace::TeamPlugin;
use engine::plugin_provision::PluginSkill;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Largest record or settings file read, in bytes.
const MAX_RECORD_BYTES: u64 = 1024 * 1024;
/// Most plugins read per harness.
const MAX_PLUGINS: usize = 1_000;
/// Most cached versions of one Codex plugin read.
const MAX_VERSIONS: usize = 16;
/// Most managed drop-in files read.
const MAX_DROP_INS: usize = 256;
/// Most entries one plugin folder may hold before it is not read at all.
const MAX_TREE_ENTRIES: usize = 4_096;
/// Longest plugin id part, in bytes.
const MAX_ID_PART_BYTES: usize = 128;

type Reader = fn(&HarnessPlugins, &[Project]) -> Option<PluginRecords>;

/// A registered plugin reader, as a spec names it (`reader = "claude-code"`): the one place
/// plugin readers are registered. An unknown id fails to load.
#[derive(Clone, Copy, Debug, serde::Deserialize, Eq, PartialEq)]
#[serde(try_from = "String")]
pub enum PluginReader {
    ClaudeCode,
    Codex,
}

impl TryFrom<String> for PluginReader {
    type Error = String;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        match id.as_str() {
            "claude-code" => Ok(Self::ClaudeCode),
            "codex" => Ok(Self::Codex),
            _ => Err(format!("unknown plugin reader {id}")),
        }
    }
}

impl PluginReader {
    fn read(self) -> Reader {
        match self {
            Self::ClaudeCode => claude::read,
            Self::Codex => codex::read,
        }
    }
}

/// Whether `harness` can load plugins (its spec has a `[plugins]` reader), so its Skill Targets
/// wait for the first plugin observation.
#[must_use]
pub fn loads_plugins(harness: HarnessId) -> bool {
    spec(harness).plugins.is_some()
}

/// Every harness that can load plugins.
#[must_use]
pub fn plugin_harnesses() -> Vec<HarnessId> {
    crate::inventory::supported_harnesses()
        .into_iter()
        .filter(|harness| loads_plugins(*harness))
        .collect()
}

/// The plugin whose folder a harness's copy of a skill links into, if any.
///
/// For example `~/.agents/skills/review` linking to a skill inside `~/.claude/plugins`. The name
/// is the plugin's as the folder layout gives it: untrusted text.
///
/// Kitling never writes into a plugin folder: the plugin owns it and replaces it when it
/// updates. Only paths are compared, so delivery decisions still read nothing.
#[must_use]
pub fn linked_plugin(
    environment: &HarnessEnvironment,
    source: &domain::resource::NativeSourceRef,
) -> Option<String> {
    if source.logical_path == source.real_path {
        return None;
    }
    let real = Path::new(&source.real_path);
    plugin_harnesses()
        .into_iter()
        .filter_map(|harness| HarnessPlugins::resolve(environment, harness))
        .find_map(|reader| {
            // The plugin folder holds the cache and the marketplaces (`~/.claude/plugins`); the
            // harness's config folder around it holds its own skills.
            let plugin_folder = reader.cache.parent()?;
            let relative = real.strip_prefix(plugin_folder).ok()?;
            Some(
                plugin_name_in(relative)
                    .unwrap_or_else(|| crate::spec::display_name(reader.harness).to_owned()),
            )
        })
}

/// The plugin's folder name in a path below a harness's plugin folder: the folder after the last
/// `plugins` (a marketplace's `plugins/<plugin>/skills/...`), else the one a cache keeps
/// (`cache/<marketplace>/<plugin>/<version>/...`).
fn plugin_name_in(relative: &Path) -> Option<String> {
    let parts = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>();
    let after_plugins = parts
        .iter()
        .rposition(|part| *part == "plugins")
        .and_then(|index| parts.get(index + 1));
    let cached = if parts.first() == Some(&"cache") {
        parts.get(2)
    } else {
        None
    };
    after_plugins.or(cached).map(|name| (*name).to_owned())
}

/// The Targets whose copy of `resource` links into a plugin folder, each with its plugin.
///
/// Each plugin is named by [`linked_plugin`]. Automatic delivery treats these Targets like ones
/// an enabled plugin provides, so it never tries to write through the link.
#[must_use]
pub fn targets_linked_into_plugins(
    environment: &HarnessEnvironment,
    resource: &domain::resource::Resource,
    targets: &[domain::installation::HarnessTarget],
) -> Vec<(String, String)> {
    if resource.kind != domain::resource::ResourceKind::Skill {
        return Vec::new();
    }
    targets
        .iter()
        .filter_map(|target| {
            resource
                .sources
                .iter()
                .filter(|source| {
                    crate::inventory::source_matches_target(
                        environment,
                        source,
                        target,
                        resource.kind,
                    )
                })
                .find_map(|source| linked_plugin(environment, source))
                .map(|plugin| (target.id.to_string(), plugin))
        })
        .collect()
}

/// A plugin id, `name@marketplace`: each part letters, digits, `.`, `_`, and `-`, starting with
/// a letter or digit (the rule both harnesses document).
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
struct PluginId {
    name: String,
    marketplace: String,
}

/// The team plugins the Project at `project` enables in its committed `.claude/settings.json`,
/// read without following a link. `settings.local.json` is the user's own and never counts.
#[must_use]
pub fn team_plugins(project: &Path) -> Vec<TeamPlugin> {
    let settings = project.join(".claude").join("settings.json");
    read_project_record(project, &settings)
        .ok()
        .flatten()
        .map(|bytes| claude::team_plugins(&bytes))
        .unwrap_or_default()
}

impl PluginId {
    fn parse(value: &str) -> Option<Self> {
        let (name, marketplace) = value.rsplit_once('@')?;
        let part = |part: &str| {
            !part.is_empty()
                && part.len() <= MAX_ID_PART_BYTES
                && part.starts_with(|character: char| character.is_ascii_alphanumeric())
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
                && !part.contains("..")
        };
        (part(name) && part(marketplace)).then(|| Self {
            name: name.to_owned(),
            marketplace: marketplace.to_owned(),
        })
    }
}

type Enablement = BTreeMap<PluginId, bool>;

/// Where an install applies.
#[derive(Clone, Debug, Eq, PartialEq)]
enum InstallScope {
    /// Every Project and the user scope.
    User,
    /// One Project folder.
    Project(PathBuf),
}

/// One install a record names; its paths are not checked yet.
#[derive(Clone, Debug)]
struct RecordedInstall {
    id: PluginId,
    scope: InstallScope,
    /// The plugin folder, or every cached version of it (Codex): a skill counts only when every
    /// version holds it with the same bytes.
    install_paths: Vec<PathBuf>,
}

/// What a reader found.
#[derive(Debug, Default)]
struct PluginRecords {
    installs: Vec<RecordedInstall>,
    /// Marketplace name to the repository identity it was added from.
    marketplaces: BTreeMap<String, String>,
    /// Enablement in the user settings.
    user: Enablement,
    /// Enablement each trusted Project's own settings decide (merged, highest precedence
    /// last), by Project path: only the Projects whose settings could be read.
    projects: BTreeMap<PathBuf, Enablement>,
    /// Whether some trusted Project's settings could not be read.
    unreadable_project: bool,
    /// Plugins the managed settings turn off everywhere.
    managed_off: BTreeSet<PluginId>,
}

/// `(kind, size, mtime, inode, device)` of a file, or `None` when it is absent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileStamp {
    kind: EntryKind,
    len: u64,
    modified: Option<std::time::SystemTime>,
    identity: (Option<u64>, Option<u64>),
}

fn stamp(path: &Path) -> Option<FileStamp> {
    let metadata = fs::symlink_metadata(path).ok()?;
    let file_type = metadata.file_type();
    let kind = if file_type.is_symlink() {
        EntryKind::Symlink
    } else if file_type.is_dir() {
        EntryKind::Directory
    } else if file_type.is_file() {
        // Whether it is executable does not change which entries a bundle admits.
        EntryKind::File {
            executable: false,
            size: metadata.len(),
        }
    } else {
        EntryKind::Special
    };
    Some(FileStamp {
        kind,
        len: metadata.len(),
        modified: metadata.modified().ok(),
        identity: crate::filesystem::inspection::file_identity(&metadata),
    })
}

type Stamps = Vec<(PathBuf, Option<FileStamp>)>;

/// Every entry below `folder` with its stamp, without following a link; `None` when there are
/// more than [`MAX_TREE_ENTRIES`]. Any change to a file or folder in a plugin changes this.
/// A version-control folder is stamped but not walked: no bundle holds what it contains.
fn tree_stamps(folder: &Path) -> Option<Stamps> {
    let mut stamps = Vec::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(entries) = fs::read_dir(&next) else {
            stamps.push((next, None));
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let entry_stamp = stamp(&path);
            if entry_stamp.is_some_and(|stamp| stamp.kind == EntryKind::Directory)
                && !crate::bundle_entries::is_version_control(&entry.file_name())
            {
                pending.push(path.clone());
            }
            stamps.push((path, entry_stamp));
            if stamps.len() > MAX_TREE_ENTRIES {
                return None;
            }
        }
    }
    stamps.sort_by(|left, right| left.0.cmp(&right.0));
    Some(stamps)
}

/// One plugin folder's skills, kept while every entry in the folder keeps its stamp.
#[derive(Clone, Debug)]
struct CachedPlugin {
    tree: Stamps,
    skills: Vec<(Option<String>, BundleDigest)>,
}

/// What one observation read, so the next can tell whether anything changed.
///
/// It holds the stamp of every record file and folder it compares, and each plugin folder's
/// skills with the stamps of every entry in it; comparing them reads no byte.
#[derive(Clone, Debug, Default)]
pub struct PluginReadState {
    stamps: Stamps,
    plugins: HashMap<PathBuf, CachedPlugin>,
}

/// One observation: what it read, and the skills the enabled plugins provide.
#[derive(Debug)]
pub struct PluginRead {
    pub state: PluginReadState,
    pub skills: Vec<PluginSkill>,
}

/// Reads the plugin records of every harness in `active`, with the settings of `projects`
/// (only trusted Projects).
///
/// With `previous` (the last committed observation's state) it returns `None`, reading nothing
/// but stamps, when no record file, folder, or plugin entry changed; a plugin folder whose
/// entries kept their stamps reuses its skills. Holds no lock and keeps no state: the caller
/// keeps the inventory (`storage`'s plugin cache).
#[must_use]
pub fn read_plugins(
    environment: &HarnessEnvironment,
    active: &[HarnessId],
    projects: &[Project],
    previous: Option<&PluginReadState>,
) -> Option<PluginRead> {
    let readers = active
        .iter()
        .filter_map(|harness| HarnessPlugins::resolve(environment, *harness))
        .collect::<Vec<_>>();
    let stamps = readers
        .iter()
        .flat_map(|reader| reader.stamped_paths(projects))
        .map(|path| {
            let stamp = stamp(&path);
            (path, stamp)
        })
        .collect::<Vec<_>>();
    if let Some(previous) = previous
        && previous.stamps == stamps
        && previous
            .plugins
            .iter()
            .all(|(folder, cached)| tree_stamps(folder).as_ref() == Some(&cached.tree))
    {
        return None;
    }
    let empty = HashMap::new();
    let cached = previous.map_or(&empty, |previous| &previous.plugins);
    let mut plugins = HashMap::new();
    let skills = readers
        .iter()
        .flat_map(|reader| reader.observe(projects, cached, &mut plugins))
        .collect();
    Some(PluginRead {
        state: PluginReadState { stamps, plugins },
        skills,
    })
}

/// The record files and folders to watch for what the active harnesses provide.
///
/// They are the settings files, install and marketplace records, the plugin cache folder, each
/// trusted Project's settings files, and managed settings. Plugin folders are left out; an
/// observation stamps them itself.
#[must_use]
pub fn plugin_watch_roots(
    environment: &HarnessEnvironment,
    active: &[HarnessId],
    projects: &[Project],
) -> Vec<PathBuf> {
    active
        .iter()
        .filter_map(|harness| HarnessPlugins::resolve(environment, *harness))
        .flat_map(|reader| reader.watched_paths(projects))
        .collect()
}

/// Managed settings resolved below one folder.
struct ManagedPaths {
    settings: PathBuf,
    drop_ins: Option<PathBuf>,
}

/// One harness's plugin spec with its paths resolved.
struct HarnessPlugins {
    harness: HarnessId,
    spec: &'static PluginsSpec,
    root: PathBuf,
    cache: PathBuf,
    managed: Option<ManagedPaths>,
}

impl HarnessPlugins {
    fn resolve(environment: &HarnessEnvironment, harness: HarnessId) -> Option<Self> {
        let harness_spec = spec(harness);
        let plugins = harness_spec.plugins.as_ref()?;
        let root = environment
            .root(&harness_spec.id, &plugins.root)?
            .to_path_buf();
        let managed = plugins.managed.as_ref().and_then(|managed| {
            let folder = environment.managed_root(managed.system_folder())?;
            Some(ManagedPaths {
                settings: folder.join(&managed.settings),
                drop_ins: managed.drop_ins.as_ref().map(|path| folder.join(path)),
            })
        });
        Some(Self {
            harness,
            spec: plugins,
            cache: root.join(&plugins.cache),
            root,
            managed,
        })
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    fn project_settings(&self, project: &Project) -> Vec<PathBuf> {
        self.spec
            .project_settings
            .iter()
            .map(|relative| Path::new(&project.path).join(relative))
            .collect()
    }

    /// The paths to watch (see [`plugin_watch_roots`]).
    fn watched_paths(&self, projects: &[Project]) -> Vec<PathBuf> {
        let mut paths = [
            self.spec.records.as_deref(),
            self.spec.marketplaces.as_deref(),
            Some(self.spec.user_settings.as_str()),
        ]
        .into_iter()
        .flatten()
        .map(|relative| self.path(relative))
        .collect::<Vec<_>>();
        paths.push(self.cache.clone());
        paths.extend(
            projects
                .iter()
                .flat_map(|project| self.project_settings(project)),
        );
        if let Some(managed) = &self.managed {
            paths.push(managed.settings.clone());
            paths.extend(managed.drop_ins.clone());
        }
        paths
    }

    /// Every file and folder whose stamp an unchanged observation compares: the watched
    /// paths, the plugin cache's marketplace, plugin, and version folders, and each managed
    /// drop-in file.
    fn stamped_paths(&self, projects: &[Project]) -> Vec<PathBuf> {
        let mut paths = self.watched_paths(projects);
        for marketplace in real_subfolders(&self.cache, MAX_PLUGINS) {
            for plugin in real_subfolders(&marketplace, MAX_PLUGINS) {
                paths.extend(real_subfolders(&plugin, MAX_VERSIONS + 1));
                paths.push(plugin);
            }
            paths.push(marketplace);
        }
        if let Some(drop_ins) = self
            .managed
            .as_ref()
            .and_then(|managed| managed.drop_ins.as_ref())
        {
            paths.extend(drop_in_files(drop_ins).unwrap_or_default());
        }
        paths
    }

    fn observe(
        &self,
        projects: &[Project],
        previous: &HashMap<PathBuf, CachedPlugin>,
        next: &mut HashMap<PathBuf, CachedPlugin>,
    ) -> Vec<PluginSkill> {
        // A symlinked plugin cache is never read through.
        if !is_real_folder(&self.cache) {
            return Vec::new();
        }
        let Some(records) = (self.spec.reader.read())(self, projects) else {
            return Vec::new();
        };
        let mut skills = Vec::new();
        for install in records.installs.iter().take(MAX_PLUGINS) {
            if records.managed_off.contains(&install.id) {
                continue;
            }
            // A trusted Project that turns the plugin off, or whose settings Kitling cannot
            // read, may not load it, so the user Target does not count as provided.
            let user = install.scope == InstallScope::User
                && records.user.get(&install.id) == Some(&true)
                && !records.unreadable_project
                && records
                    .projects
                    .values()
                    .all(|enabled| enabled.get(&install.id) != Some(&false));
            let enabled_projects = records
                .projects
                .iter()
                .filter(|(path, enabled)| {
                    enabled.get(&install.id) == Some(&true)
                        && match &install.scope {
                            InstallScope::User => true,
                            InstallScope::Project(project) => same_folder(project, path),
                        }
                })
                .map(|(path, _)| path.clone())
                .collect::<BTreeSet<_>>();
            if !user && enabled_projects.is_empty() {
                continue;
            }
            let folder = match install.install_paths.as_slice() {
                [install_path] => self.plugin_folder(install_path),
                _ => None,
            };
            for (path, digest) in self.install_skills(install, previous, next) {
                skills.push(PluginSkill {
                    harness: self.harness,
                    plugin: install.id.name.clone(),
                    marketplace_repository: records
                        .marketplaces
                        .get(&install.id.marketplace)
                        .cloned(),
                    marketplace: install.id.marketplace.clone(),
                    path,
                    digest,
                    user,
                    projects: enabled_projects.clone(),
                    folder: folder.clone(),
                });
            }
        }
        skills
    }

    /// The skills every folder of `install` holds with the same bytes.
    fn install_skills(
        &self,
        install: &RecordedInstall,
        previous: &HashMap<PathBuf, CachedPlugin>,
        next: &mut HashMap<PathBuf, CachedPlugin>,
    ) -> Vec<(Option<String>, BundleDigest)> {
        let mut common: Option<Vec<(Option<String>, BundleDigest)>> = None;
        for install_path in &install.install_paths {
            let Some(folder) = self.plugin_folder(install_path) else {
                return Vec::new();
            };
            let skills = plugin_skills(&folder, previous, next);
            common = Some(match common {
                None => skills,
                Some(common) => common
                    .into_iter()
                    .filter(|skill| skills.contains(skill))
                    .collect(),
            });
        }
        common.unwrap_or_default()
    }

    /// The plugin folder a record names, when it lies strictly below the plugin cache (as
    /// written, or below the resolved cache) through real folders only; `None` otherwise.
    fn plugin_folder(&self, install_path: &Path) -> Option<PathBuf> {
        if !install_path.is_absolute()
            || install_path.components().any(|component| {
                !matches!(
                    component,
                    Component::Normal(_) | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            return None;
        }
        let resolved = fs::canonicalize(&self.cache).ok();
        let relative = install_path
            .strip_prefix(&self.cache)
            .ok()
            .or_else(|| install_path.strip_prefix(resolved.as_ref()?).ok())?;
        let folder = self.cache.join(relative);
        crate::filesystem::confinement::validate_existing_ancestors(&self.cache, &folder).ok()?;
        is_real_folder(&folder).then_some(folder)
    }
}

/// Whether two folder paths name one folder, as written or once resolved.
fn same_folder(left: &Path, right: &Path) -> bool {
    left == right
        || matches!(
            (fs::canonicalize(left), fs::canonicalize(right)),
            (Ok(left), Ok(right)) if left == right
        )
}

/// The real (not symlinked) subfolders of `folder`, sorted, at most `limit`.
fn real_subfolders(folder: &Path, limit: usize) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut folders = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| is_real_folder(path))
        .take(limit)
        .collect::<Vec<_>>();
    folders.sort();
    folders
}

fn is_real_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// A plugin folder's skills with their bundle digests, reusing the last observation's when no
/// entry in the folder changed.
fn plugin_skills(
    folder: &Path,
    previous: &HashMap<PathBuf, CachedPlugin>,
    next: &mut HashMap<PathBuf, CachedPlugin>,
) -> Vec<(Option<String>, BundleDigest)> {
    let Some(tree) = tree_stamps(folder) else {
        return Vec::new();
    };
    let skills = match previous.get(folder) {
        Some(cached) if cached.tree == tree => cached.skills.clone(),
        _ => read_plugin_skills(folder, &tree),
    };
    next.insert(
        folder.to_path_buf(),
        CachedPlugin {
            tree,
            skills: skills.clone(),
        },
    );
    skills
}

fn entry_checks() -> EntryChecks {
    EntryChecks::new(
        BundleLimits::STANDARD,
        EntryOptions {
            skip_version_control: true,
        },
    )
}

/// Whether a bundle read left out only version-control entries, which no bundle holds.
fn nothing_left_out(checks: &EntryChecks) -> bool {
    checks
        .skipped()
        .iter()
        .all(|entry| entry.reason == SkipReason::VersionControl)
}

/// The plugin's regular files, relative to `folder`, from its stamped `tree`, when every entry
/// passes the bundle entry checks (limits, links, special files, names) with nothing left out
/// but version-control folders; `None` otherwise. Reads no file.
fn checked_plugin_files(folder: &Path, tree: &Stamps) -> Option<Vec<String>> {
    let mut checks = entry_checks();
    let mut files = Vec::new();
    // Sorted by path, so a folder comes before what it holds.
    for (path, stamp) in tree {
        let stamp = stamp.as_ref()?;
        let mut relative = String::new();
        for component in path.strip_prefix(folder).ok()?.components() {
            let Component::Normal(name) = component else {
                return None;
            };
            relative = EntryChecks::join(&relative, name.as_encoded_bytes()).ok()?;
        }
        match checks.admit(&relative, stamp.kind).ok()? {
            EntryDecision::Read => files.push(relative),
            EntryDecision::Descend | EntryDecision::Skip => {}
        }
    }
    nothing_left_out(&checks).then_some(files)
}

/// Reads a plugin folder's skills and digests each, as an install of that member would.
///
/// The members come from the file list in `tree` and the plugin's manifest; only each skill's
/// own folder is read. Nothing is read when the folder's entries do not pass the bundle checks,
/// and a skill whose folder changed while it was read so that something was left out counts
/// as not provided.
fn read_plugin_skills(folder: &Path, tree: &Stamps) -> Vec<(Option<String>, BundleDigest)> {
    let Some(paths) = checked_plugin_files(folder, tree) else {
        return Vec::new();
    };
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let content = if crate::marketplace::plugin::PLUGIN_MANIFESTS.contains(&path.as_str()) {
            match read_plugin_file(&folder.join(&path)) {
                Some(content) => content,
                None => return Vec::new(),
            }
        } else {
            Vec::new()
        };
        files.push(UpstreamFile {
            path,
            content,
            executable: false,
        });
    }
    let Ok(members) = crate::marketplace::plugin::skill_members(&files) else {
        return Vec::new();
    };
    let plugin_name = folder
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("plugin");
    members
        .into_iter()
        .filter_map(|(path, _)| {
            let name = path
                .as_ref()
                .and_then(|path| path.as_str().rsplit('/').next())
                .unwrap_or(plugin_name);
            let root = path
                .as_ref()
                .map_or_else(|| folder.to_path_buf(), |path| folder.join(path.as_str()));
            let mut checks = entry_checks();
            let Ok(Ok(mut read)) =
                crate::discovery::bundle::read_checked_bundle(&root, &mut checks)
            else {
                return None;
            };
            count_plugin_file_reads(read.len());
            if !nothing_left_out(&checks) {
                return None;
            }
            if path.is_none() {
                // A plugin of one root skill: its components are not part of the skill.
                read.retain(|file| {
                    !crate::marketplace::plugin::is_component(&file.manifest.relative_path)
                });
            }
            let bundle =
                crate::folder_import::skill_bundle(name.to_owned(), read, Vec::new()).ok()?;
            Some((path.map(|path| path.to_string()), bundle.digest))
        })
        .collect()
}

/// A plugin's manifest, read without following a link and within [`MAX_RECORD_BYTES`].
fn read_plugin_file(path: &Path) -> Option<Vec<u8>> {
    let content = read_record(path).ok()??;
    count_plugin_file_reads(1);
    Some(content)
}

#[cfg(test)]
mod plugin_file_reads {
    //! Counts plugin files read on this thread (a test hook).
    use std::cell::Cell;

    thread_local! {
        static READS: Cell<usize> = const { Cell::new(0) };
    }

    pub fn add(count: usize) {
        READS.with(|reads| reads.set(reads.get() + count));
    }

    pub fn reset() {
        READS.with(|reads| reads.set(0));
    }

    pub fn take() -> usize {
        READS.with(|reads| reads.replace(0))
    }
}

#[cfg(test)]
fn count_plugin_file_reads(count: usize) {
    plugin_file_reads::add(count);
}

#[cfg(not(test))]
const fn count_plugin_file_reads(_count: usize) {}

/// A record or settings file: `Ok(None)` when it is absent, `Err(())` when it cannot be read
/// safely (a symlink, a special file, larger than [`MAX_RECORD_BYTES`], or changing while read).
fn read_record(path: &Path) -> Result<Option<Vec<u8>>, ()> {
    crate::filesystem::confinement::read_record(path, MAX_RECORD_BYTES).map_err(|_| ())
}

/// A Project's settings file, read only through real folders below the Project folder (a
/// symlinked `.claude` or `.codex` is unreadable, never followed).
fn read_project_record(project: &Path, path: &Path) -> Result<Option<Vec<u8>>, ()> {
    crate::filesystem::confinement::validate_existing_ancestors(project, path).map_err(|_| ())?;
    read_record(path)
}

/// The enablement each trusted Project's settings decide, highest precedence last in the spec:
/// the last file that names a plugin decides it. A Project with a settings file that cannot be
/// read is left out and reported, so a `false` Kitling could not read never turns into a
/// provided Target.
fn project_enablement(
    plugins: &HarnessPlugins,
    projects: &[Project],
    parse: impl Fn(&[u8]) -> Option<Enablement>,
) -> (BTreeMap<PathBuf, Enablement>, bool) {
    let mut unreadable = false;
    let enablement = projects
        .iter()
        .filter_map(|project| {
            let root = Path::new(&project.path);
            let mut enabled = BTreeMap::new();
            for path in plugins.project_settings(project) {
                let parsed = match read_project_record(root, &path) {
                    Ok(None) => continue,
                    Ok(Some(bytes)) => parse(&bytes),
                    Err(()) => None,
                };
                let Some(parsed) = parsed else {
                    unreadable = true;
                    return None;
                };
                enabled.extend(parsed);
            }
            Some((PathBuf::from(&project.path), enabled))
        })
        .collect();
    (enablement, unreadable)
}

/// The managed settings files: the settings file then each drop-in in name order. `Err` when
/// any of them, or the drop-in folder, exists but cannot be read safely.
fn managed_files(managed: &ManagedPaths) -> Result<Vec<Vec<u8>>, ()> {
    let mut files = Vec::new();
    files.extend(read_record(&managed.settings)?);
    if let Some(drop_ins) = &managed.drop_ins {
        for path in drop_in_files(drop_ins)? {
            files.extend(read_record(&path)?);
        }
    }
    Ok(files)
}

/// The drop-in folder's `*.json` files that are not hidden, in name order. `Ok` and empty when
/// the folder is absent; `Err` when it is not a real folder or cannot be listed.
fn drop_in_files(folder: &Path) -> Result<Vec<PathBuf>, ()> {
    match fs::symlink_metadata(folder) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Ok(metadata) if metadata.is_dir() => {}
        _ => return Err(()),
    }
    let mut files = Vec::new();
    // The listing stops as soon as there are more drop-ins than are read.
    for entry in fs::read_dir(folder).map_err(|_| ())? {
        let path = entry.map_err(|_| ())?.path();
        let drop_in = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                !name.starts_with('.')
                    && Path::new(name)
                        .extension()
                        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
            });
        if drop_in {
            if files.len() == MAX_DROP_INS {
                return Err(());
            }
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// The plugins managed settings turn off, merged in order (a later file wins). `Err` when a
/// managed file cannot be read or parsed: then no plugin of this harness counts as provided.
/// Only `false` is kept: a managed `true` may itself be overridden by a higher managed source
/// Kitling does not read (server-managed or MDM), so it never makes a Target provided.
fn managed_off(
    plugins: &HarnessPlugins,
    parse: impl Fn(&[u8]) -> Option<Enablement>,
) -> Result<BTreeSet<PluginId>, ()> {
    let Some(managed) = &plugins.managed else {
        return Ok(BTreeSet::new());
    };
    let mut merged = Enablement::new();
    for bytes in managed_files(managed)? {
        merged.extend(parse(&bytes).ok_or(())?);
    }
    Ok(merged
        .into_iter()
        .filter(|(_, enabled)| !enabled)
        .map(|(id, _)| id)
        .collect())
}

/// A repository identity from a URL a record names, through the source URL rules.
fn repository_identity(url: &str) -> Option<String> {
    domain::upstream::SourceUrl::parse(url)
        .ok()
        .map(|url| url.identity())
}

#[cfg(test)]
mod tests;
