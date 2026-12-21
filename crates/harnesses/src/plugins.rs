//! Harness plugins: which installed plugins are enabled where.
//!
//! It reads the skills, agents, and commands they provide (their members), so Kitling does not
//! deliver a second copy of a member a plugin already loads. Which Targets that covers is
//! decided in `engine::plugin_provision`; this module only reads the plain inventory: each
//! member with the install facts the harness records (commit, version, marketplace clone), and
//! the installed plugins that load nowhere.
//!
//! Each harness names a reader in its spec ([`PluginsSpec`]): [`claude`] for Claude Code's
//! install records, `enabledPlugins`, and managed settings, [`codex`] for Codex's plugin cache
//! and `config.toml`. The spec also lists the member kinds the harness loads from a plugin;
//! no other member is read.
//!
//! Every reader fails closed. A record or settings file that is missing, larger than
//! [`MAX_RECORD_BYTES`], a symlink (or below a symlinked folder), or in a format the reader does
//! not know yields no plugin, so a Target is never treated as provided by a plugin on a guess;
//! nothing here ever skips or deletes a file by itself. A plugin folder a record names is read
//! only when it lies below the harness's plugin cache (itself a real folder), every folder on
//! the way is a real folder, and its entries, listed without reading a byte, pass the bundle
//! entry checks with nothing left out but version-control folders. The markers a harness keeps
//! in a plugin folder ([`HARNESS_MARKERS`]) are never listed, stamped, or read. Its members are
//! found by the marketplace plugin layout rule ([`crate::marketplace::plugin::plugin_contents`]),
//! the same rule a marketplace source uses, from the file list and the manifest alone; then only
//! each member's own folder or file is read, through the bounded, no-follow bundle reader, and
//! digested once by [`crate::folder_import::read_upstream`], as an install of that member is.
//!
//! A project's settings may come from a cloned repository, so only trusted Projects' settings
//! are read (the caller passes those), a project enablement counts only for a plugin the user's
//! own records install for that Project (or for every Project), and a project Target matches
//! only a skill with the same bytes. Only the user's own settings decide the user Target: a
//! trusted Project's `false`, or settings Kitling cannot read, affect only that Project's Target,
//! since a user copy would load in every other repo too.
//!
//! [`read_plugins`] reads records at an observation; the inventory it found is kept by the
//! caller (`storage`'s plugin cache, next to the source inventory), whose snapshot reads
//! nothing, so delivery decisions never touch a record. An observation whose files and plugin
//! folders all keep their `(path, size, mtime, inode)` reads nothing either.

mod antigravity;
mod claude;
mod claude_cache;
mod codex;
mod copilot;
mod cursor;
mod gemini;
mod unread;

use crate::bundle_entries::{
    BundleLimits, EntryChecks, EntryDecision, EntryKind, EntryOptions, SkipReason,
};
use crate::inventory::HarnessEnvironment;
use crate::marketplace::catalog::{CatalogFile, catalog_files, parse_catalog_for};
use crate::marketplace::{CatalogError, MAX_CATALOG_BYTES};
use crate::spec::{PluginsSpec, spec};
use domain::{
    harness::HarnessId,
    identifiers::BundleDigest,
    library::Project,
    resource::ResourceKind,
    upstream::{CommitId, UpstreamFile, UpstreamPath},
};
use engine::marketplace::{MarketplaceCatalog, TeamPlugin};
use engine::plugin_provision::{DisabledPlugin, ObservedPlugins, PluginMember};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};

const MAX_RECORD_BYTES: u64 = 1024 * 1024;
const MAX_PLUGINS: usize = 1_000;
const MAX_VERSIONS: usize = 16;
/// Most `[[skills.config]]` entries read from one settings file.
const MAX_SKILL_RULES: usize = 4_096;
const MAX_DROP_INS: usize = 256;
const MAX_TREE_ENTRIES: usize = 4_096;
const MAX_ID_PART_BYTES: usize = 128;
/// Entries a harness writes into an installed plugin's folder that are not part of the plugin:
/// Claude Code's `.in_use/<pid>` for each session using it and `.orphaned_at` on a stale version.
/// They are left out at the plugin folder's root, so a session starting or ending never changes
/// what an observation compares or reads.
const HARNESS_MARKERS: [&str; 2] = [".in_use", ".orphaned_at"];

pub(crate) fn is_harness_marker(name: &OsStr) -> bool {
    HARNESS_MARKERS.iter().any(|marker| name == *marker)
}

type Reader = fn(&HarnessPlugins, &[Project]) -> Option<PluginRecords>;

#[derive(Clone, Copy, Debug, serde::Deserialize, Eq, PartialEq)]
#[serde(try_from = "String")]
pub enum PluginReader {
    ClaudeCode,
    Codex,
    Gemini,
    Copilot,
    Cursor,
    ClaudeCache,
    Antigravity,
}

impl TryFrom<String> for PluginReader {
    type Error = String;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        match id.as_str() {
            "claude-code" => Ok(Self::ClaudeCode),
            "codex" => Ok(Self::Codex),
            "gemini" => Ok(Self::Gemini),
            "copilot" => Ok(Self::Copilot),
            "cursor" => Ok(Self::Cursor),
            "claude-cache" => Ok(Self::ClaudeCache),
            "antigravity" => Ok(Self::Antigravity),
            _ => Err(format!("unknown plugin reader {id}")),
        }
    }
}

impl PluginReader {
    fn read(self) -> Reader {
        match self {
            Self::ClaudeCode => claude::read,
            Self::Codex => codex::read,
            Self::Gemini => gemini::read,
            Self::Copilot => copilot::read,
            Self::Cursor => cursor::read,
            Self::ClaudeCache => claude_cache::read,
            Self::Antigravity => antigravity::read,
        }
    }

    /// Whether the reader reads another harness's plugins (Cursor's and Amp's read Claude
    /// Code's), whose Targets never wait for the first plugin observation.
    const fn reads_another_harness(self) -> bool {
        matches!(self, Self::Cursor | Self::ClaudeCache)
    }
}

#[must_use]
pub fn loads_plugins(harness: HarnessId) -> bool {
    spec(harness).plugins.is_some()
}

#[must_use]
pub fn plugin_harnesses() -> Vec<HarnessId> {
    crate::inventory::supported_harnesses()
        .into_iter()
        .filter(|harness| loads_plugins(*harness))
        .collect()
}

/// The harnesses that load members of `kind` from their own plugins, whose Targets of that kind
/// wait for the first plugin observation.
///
/// Cursor and Amp load Claude Code's plugins but do not wait: a copy Kitling writes there before
/// the first observation, which a plugin then turns out to give, is removed on the next refresh
/// (`library-backend`'s `plugin_duplicates`).
#[must_use]
pub fn plugin_harnesses_loading(kind: ResourceKind) -> Vec<HarnessId> {
    plugin_harnesses()
        .into_iter()
        .filter(|harness| {
            spec(*harness).plugins.as_ref().is_some_and(|plugins| {
                plugins.kinds.contains(&kind) && !plugins.reader.reads_another_harness()
            })
        })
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
            // harness's config folder around it holds its own skills. Gemini CLI's and Copilot
            // CLI's plugin folders sit in the config folder beside its skills, so the plugin
            // folder is the cache itself: an extension's folder in it (Gemini), or a plugin's
            // folder in its marketplace's (Copilot).
            let depth = match reader.spec.reader {
                PluginReader::Gemini | PluginReader::Antigravity => Some(0),
                PluginReader::Copilot => Some(1),
                PluginReader::ClaudeCode
                | PluginReader::Codex
                | PluginReader::Cursor
                | PluginReader::ClaudeCache => None,
            };
            if let Some(depth) = depth {
                let relative = real.strip_prefix(&reader.cache).ok()?;
                let parts = relative
                    .components()
                    .filter_map(|component| component.as_os_str().to_str())
                    .collect::<Vec<_>>();
                return parts
                    .get(depth)
                    .or_else(|| parts.first())
                    .map(|part| (*part).to_owned());
            }
            let plugin_folder = reader.cache.parent()?;
            let relative = real.strip_prefix(plugin_folder).ok()?;
            Some(
                plugin_name_in(relative)
                    .unwrap_or_else(|| crate::spec::display_name(reader.harness).to_owned()),
            )
        })
}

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

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
struct PluginId {
    name: String,
    marketplace: String,
}

/// The team plugins the Project at `project` enables in its committed `.claude/settings.json`
/// and `.codex/config.toml`, read without following a link. `settings.local.json` is the user's
/// own and never counts.
#[must_use]
pub fn team_plugins(project: &Path) -> Vec<TeamPlugin> {
    let mut plugins = Vec::new();
    let claude_settings = project.join(".claude").join("settings.json");
    if let Ok(Some(bytes)) = read_project_record(project, &claude_settings) {
        plugins.extend(claude::team_plugins(&bytes));
    }
    let codex_config = project.join(".codex").join("config.toml");
    if let Ok(Some(bytes)) = read_project_record(project, &codex_config) {
        plugins.extend(codex::team_plugins(&bytes));
    }
    plugins.sort();
    plugins.dedup();
    plugins
}

/// The catalog of the marketplace repository `identity`, read from a harness's local clone of it.
///
/// The clone is Claude Code's `installLocation`, as [`PluginMember::marketplace_clone`] names it;
/// the catalog is the first that a catalog folder holds ([`catalog_files`]), returned with that
/// format's harness.
///
/// The file is read without following a link, only through real folders below `clone`, and
/// refused over [`MAX_CATALOG_BYTES`] before it is parsed. Nothing is fetched.
pub fn read_clone_catalog(
    clone: &Path,
    identity: &str,
) -> Result<(MarketplaceCatalog, HarnessId), CatalogError> {
    for CatalogFile {
        folder,
        file,
        harness,
    } in catalog_files()
    {
        let path = clone.join(folder).join(file);
        crate::filesystem::confinement::validate_existing_ancestors(clone, &path)
            .map_err(|_| CatalogError::Invalid("its folder is a link".to_owned()))?;
        let bytes =
            match crate::filesystem::confinement::read_record(&path, MAX_CATALOG_BYTES as u64) {
                Ok(None) => continue,
                Ok(Some(bytes)) => bytes,
                Err(crate::filesystem::confinement::RecordReadError::TooLarge) => {
                    return Err(CatalogError::TooLarge);
                }
                Err(_) => return Err(CatalogError::Invalid("it could not be read".to_owned())),
            };
        return Ok((parse_catalog_for(&bytes, identity, harness)?, harness));
    }
    Err(CatalogError::Missing)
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

#[derive(Clone, Debug, Eq, PartialEq)]
enum InstallScope {
    User,
    Project(PathBuf),
}

#[derive(Clone, Debug)]
struct RecordedInstall {
    id: PluginId,
    scope: InstallScope,
    /// The plugin folder, or every cached version of it (Codex): a member counts only when
    /// every version holds it with the same bytes.
    install_paths: Vec<PathBuf>,
    /// The commit the harness installed the plugin from (`gitCommitSha`): untrusted text.
    commit: Option<String>,
    /// The plugin version the harness records: untrusted text.
    version: Option<String>,
    /// The harness whose plugin this is, when the harness reading it loads another harness's
    /// plugins (Cursor loads Claude Code's); `None` for its own.
    owner: Option<HarnessId>,
    /// The cache the plugin lies in, for a plugin the harness only caches while its account
    /// server decides whether it is on (Cursor's marketplace plugins): its members go to
    /// [`ObservedPlugins::cached`] and never provide a Target.
    unconfirmed_cache: Option<PathBuf>,
}

#[derive(Debug, Default)]
struct PluginRecords {
    installs: Vec<RecordedInstall>,
    marketplaces: BTreeMap<String, String>,
    marketplace_clones: BTreeMap<String, PathBuf>,
    bundled_marketplaces: BTreeSet<String>,
    user: Enablement,
    projects: BTreeMap<PathBuf, Enablement>,
    managed_off: BTreeSet<PluginId>,
    /// The user's rules turning single skills on and off, for a harness that can turn one skill
    /// of a plugin off (Codex, Gemini CLI); `None` for one that cannot.
    skill_rules: Option<SkillRules>,
}

/// A harness's rules turning single skills on and off, in order, and how it names a plugin's
/// skills: `<plugin>:<skill>`, compared exactly (Codex), or the bare skill name, compared without
/// case (Gemini CLI).
#[derive(Debug, Default)]
struct SkillRules {
    rules: Vec<SkillRule>,
    namespaced: bool,
}

/// One rule turning skills on or off: by the name the harness knows a skill by, or by the path
/// of its entrypoint. The last rule matching a skill wins.
#[derive(Clone, Debug, Eq, PartialEq)]
enum SkillRule {
    Name(String, bool),
    Path(PathBuf, bool),
}

/// How the harness turns `member` of `install` off on its own, by `rules`: its name there
/// (`<plugin>:<skill>` with the manifest's name, else the plugin's, or the bare skill name), and
/// whether the last rule matching that name or its `SKILL.md` in any cached version turns it off.
fn skill_switch(
    rules: &SkillRules,
    install: &RecordedInstall,
    member: &FolderMember,
) -> engine::read_models::SkillSwitch {
    let name = if rules.namespaced {
        format!(
            "{}:{}",
            member.namespace.as_deref().unwrap_or(&install.id.name),
            member.name
        )
    } else {
        member.name.clone()
    };
    let entrypoints = install
        .install_paths
        .iter()
        .map(|root| {
            member
                .path
                .as_deref()
                .map_or_else(|| root.clone(), |path| root.join(path))
                .join("SKILL.md")
        })
        .collect::<Vec<_>>();
    let off = rules.rules.iter().rev().find_map(|rule| match rule {
        SkillRule::Name(rule_name, enabled) => if rules.namespaced {
            *rule_name == name
        } else {
            rule_name.to_lowercase() == name.to_lowercase()
        }
        .then_some(*enabled),
        SkillRule::Path(path, enabled) => entrypoints
            .iter()
            .any(|entrypoint| crate::filesystem::paths_equivalent(path, entrypoint))
            .then_some(*enabled),
    }) == Some(false);
    engine::read_models::SkillSwitch { name, off }
}

/// `(kind, size, mtime, inode, device)` of a file, or `None` when it is absent.
///
/// A folder's size and mtime are left out: they change only when an entry is added, removed, or
/// renamed in it, which the entries compared beside it already show, and a harness marker
/// coming and going in a plugin folder must not change it.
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
    let folder = file_type.is_dir();
    Some(FileStamp {
        kind,
        len: if folder { 0 } else { metadata.len() },
        modified: if folder {
            None
        } else {
            metadata.modified().ok()
        },
        identity: crate::filesystem::inspection::file_identity(&metadata),
    })
}

type Stamps = Vec<(PathBuf, Option<FileStamp>)>;

fn tree_stamps(folder: &Path) -> Option<Stamps> {
    let mut stamps = Vec::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(entries) = fs::read_dir(&next) else {
            stamps.push((next, None));
            continue;
        };
        let root = next == folder;
        for entry in entries.filter_map(Result::ok) {
            if root && is_harness_marker(&entry.file_name()) {
                continue;
            }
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

#[derive(Clone, Debug, Eq, PartialEq)]
struct FolderMember {
    kind: ResourceKind,
    path: Option<String>,
    digest: BundleDigest,
    /// The member's own name (a skill's frontmatter `name`): untrusted text.
    name: String,
    /// The plugin's name in its manifest, which namespaces its skills: untrusted text.
    namespace: Option<String>,
}

#[derive(Clone, Debug)]
struct CachedPlugin {
    tree: Stamps,
    members: Vec<FolderMember>,
}

/// What one observation read, so the next can tell whether anything changed.
///
/// It holds the stamp of every record file and folder it compares, and each plugin folder's
/// members with the stamps of every entry in it; comparing them reads no byte.
#[derive(Clone, Debug, Default)]
pub struct PluginReadState {
    stamps: Stamps,
    plugins: HashMap<PathBuf, CachedPlugin>,
}

#[derive(Debug)]
pub struct PluginRead {
    pub state: PluginReadState,
    pub plugins: ObservedPlugins,
}

/// Reads the plugin records of every harness in `active`, with the settings of `projects`
/// (only trusted Projects).
///
/// With `previous` (the last committed observation's state) it returns `None`, reading nothing
/// but stamps, when no record file, folder, or plugin entry changed; a plugin folder whose
/// entries kept their stamps reuses its members. Holds no lock and keeps no state: the caller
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
        .chain(
            active
                .iter()
                .flat_map(|harness| unread::stamped_paths(environment, *harness)),
        )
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
    let mut observed = ObservedPlugins::default();
    for reader in &readers {
        reader.observe(projects, cached, &mut plugins, &mut observed);
    }
    observed.unread = active
        .iter()
        .filter_map(|harness| Some((*harness, unread::count(environment, *harness)?)))
        .collect();
    observed.disabled.sort();
    observed.disabled.dedup();
    observed.read.sort();
    observed.read.dedup();
    observed.user_enabled.sort();
    observed.user_enabled.dedup();
    observed.project_enabled.sort();
    observed.project_enabled.dedup();
    Some(PluginRead {
        state: PluginReadState { stamps, plugins },
        plugins: observed,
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
        .chain(
            active
                .iter()
                .flat_map(|harness| unread::watched_paths(environment, *harness)),
        )
        .collect()
}

/// `harness`'s plugin cache folder (`~/.claude/plugins/cache` for Claude Code), if it reads
/// plugins.
#[must_use]
pub fn plugin_cache(environment: &HarnessEnvironment, harness: HarnessId) -> Option<PathBuf> {
    HarnessPlugins::resolve(environment, harness).map(|reader| reader.cache)
}

struct ManagedPaths {
    settings: PathBuf,
    drop_ins: Option<PathBuf>,
}

struct HarnessPlugins {
    harness: HarnessId,
    spec: &'static PluginsSpec,
    root: PathBuf,
    cache: PathBuf,
    managed: Option<ManagedPaths>,
    /// The harness's own skills folder that takes Kitling's placeholders (Amp's), whose
    /// placeholders are the skills turned off there.
    placeholders: Option<PathBuf>,
    /// The cache of the harness's own marketplace plugins, beside the plugins it reads from
    /// another harness (Cursor's `~/.cursor/plugins/cache`).
    own_cache: Option<PathBuf>,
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
            placeholders: crate::skill_placeholders::folder(environment, harness),
            own_cache: (plugins.reader == PluginReader::Cursor)
                .then(|| environment.root(&harness_spec.id, "config"))
                .flatten()
                .map(|config| config.join("plugins/cache")),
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
        paths.extend(self.own_cache.clone());
        paths.extend(self.placeholders.clone());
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

    fn stamped_paths(&self, projects: &[Project]) -> Vec<PathBuf> {
        let mut paths = self.watched_paths(projects);
        for marketplace in real_subfolders(&self.cache, MAX_PLUGINS) {
            for plugin in real_subfolders(&marketplace, MAX_PLUGINS) {
                paths.extend(real_subfolders(&plugin, MAX_VERSIONS + 1));
                paths.push(plugin);
            }
            paths.push(marketplace);
        }
        // Cursor marks a version it finished downloading: the mark coming changes the list.
        if let Some(cache) = &self.own_cache {
            for marketplace in real_subfolders(cache, MAX_PLUGINS) {
                for plugin in real_subfolders(&marketplace, MAX_PLUGINS) {
                    for version in real_subfolders(&plugin, MAX_VERSIONS + 1) {
                        paths.push(version.join(cursor::CACHE_COMPLETE));
                        paths.push(version);
                    }
                    paths.push(plugin);
                }
                paths.push(marketplace);
            }
        }
        // A folder's stamp leaves out its entries, so each placeholder's mark is stamped: one
        // coming or going changes the list.
        if let Some(folder) = &self.placeholders {
            paths.extend(
                crate::skill_placeholders::placeholders(folder)
                    .into_iter()
                    .map(|name| folder.join(name).join(crate::skill_placeholders::MARK)),
            );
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

    #[allow(clippy::too_many_lines)]
    fn observe(
        &self,
        projects: &[Project],
        previous: &HashMap<PathBuf, CachedPlugin>,
        next: &mut HashMap<PathBuf, CachedPlugin>,
        observed: &mut ObservedPlugins,
    ) {
        // A symlinked plugin cache is never read through.
        if !is_real_folder(&self.cache) && !self.own_cache.as_deref().is_some_and(is_real_folder) {
            return;
        }
        let Some(records) = (self.spec.reader.read())(self, projects) else {
            return;
        };
        observed.read.push(self.harness);
        let mut loaded = BTreeSet::new();
        for install in records.installs.iter().take(MAX_PLUGINS) {
            if records.managed_off.contains(&install.id) {
                continue;
            }
            if install.scope == InstallScope::User
                && install.unconfirmed_cache.is_none()
                && records.user.get(&install.id) == Some(&true)
            {
                observed.user_enabled.push((
                    self.harness,
                    format!("{}@{}", install.id.name, install.id.marketplace),
                ));
            }
            // Only the user's own settings decide the user Target: a Kitling copy there would load
            // in every repo, so a Project that turns the plugin off (or whose settings Kitling
            // cannot read) adds none; Project Targets follow each Project's own settings.
            let user =
                install.scope == InstallScope::User && records.user.get(&install.id) == Some(&true);
            let enabled_projects = records
                .projects
                .iter()
                .filter(|(path, enabled)| {
                    enabled.get(&install.id) == Some(&true)
                        && match &install.scope {
                            InstallScope::User => true,
                            InstallScope::Project(project) => {
                                crate::filesystem::paths_equivalent(project, path)
                            }
                        }
                })
                .map(|(path, _)| path.clone())
                .collect::<BTreeSet<_>>();
            if install.unconfirmed_cache.is_none() && !enabled_projects.is_empty() {
                let plugin_id = format!("{}@{}", install.id.name, install.id.marketplace);
                for path in &enabled_projects {
                    observed
                        .project_enabled
                        .push((self.harness, plugin_id.clone(), path.clone()));
                }
            }
            if !user && enabled_projects.is_empty() {
                continue;
            }
            loaded.insert(&install.id);
            let folder = match install.install_paths.as_slice() {
                [install_path] => self.plugin_folder(install, install_path),
                _ => None,
            };
            let marketplace_clone = records
                .marketplace_clones
                .get(&install.id.marketplace)
                .and_then(|clone| self.marketplace_clone(clone));
            let commit = install
                .commit
                .as_deref()
                .and_then(|commit| CommitId::parse(commit).ok());
            for member in self.install_members(install, previous, next) {
                let switch = records
                    .skill_rules
                    .as_ref()
                    .filter(|_| member.kind == ResourceKind::Skill)
                    .map(|rules| skill_switch(rules, install, &member));
                let marketplace_repository =
                    records.marketplaces.get(&install.id.marketplace).cloned();
                let bundled = marketplace_repository.is_none()
                    && self.is_bundled_marketplace(&records, &install.id.marketplace);
                let member = PluginMember {
                    harness: self.harness,
                    plugin: install.id.name.clone(),
                    marketplace_repository,
                    marketplace: install.id.marketplace.clone(),
                    kind: member.kind,
                    path: member.path,
                    digest: member.digest,
                    user,
                    projects: enabled_projects.clone(),
                    folder: folder.clone(),
                    commit: commit.clone(),
                    version: install.version.clone(),
                    marketplace_clone: marketplace_clone.clone(),
                    switch,
                    from: install.owner,
                    bundled,
                };
                if install.unconfirmed_cache.is_some() {
                    observed.cached.push(member);
                } else {
                    observed.members.push(member);
                }
            }
        }
        self.disabled(&records, &loaded, &mut observed.disabled);
    }

    fn is_bundled_marketplace(&self, records: &PluginRecords, marketplace: &str) -> bool {
        self.spec
            .bundled_marketplaces
            .iter()
            .any(|name| name == marketplace)
            || records.bundled_marketplaces.contains(marketplace)
    }

    /// The installs of `records` no scope loads (`loaded` holds the ones some scope does).
    fn disabled(
        &self,
        records: &PluginRecords,
        loaded: &BTreeSet<&PluginId>,
        disabled: &mut Vec<DisabledPlugin>,
    ) {
        disabled.extend(
            records
                .installs
                .iter()
                .take(MAX_PLUGINS)
                .filter(|install| !loaded.contains(&install.id))
                .map(|install| DisabledPlugin {
                    harness: self.harness,
                    plugin: install.id.name.clone(),
                    marketplace: install.id.marketplace.clone(),
                    marketplace_repository: records
                        .marketplaces
                        .get(&install.id.marketplace)
                        .cloned(),
                }),
        );
    }

    fn install_members(
        &self,
        install: &RecordedInstall,
        previous: &HashMap<PathBuf, CachedPlugin>,
        next: &mut HashMap<PathBuf, CachedPlugin>,
    ) -> Vec<FolderMember> {
        let mut common: Option<Vec<FolderMember>> = None;
        for install_path in &install.install_paths {
            let Some(folder) = self.plugin_folder(install, install_path) else {
                return Vec::new();
            };
            let mut members = plugin_members(&folder, previous, next);
            members.retain(|member| self.spec.kinds.contains(&member.kind));
            common = Some(match common {
                None => members,
                Some(common) => common
                    .into_iter()
                    .filter(|member| members.contains(member))
                    .collect(),
            });
        }
        common.unwrap_or_default()
    }

    /// The folder of `install` at `install_path`, below the cache it lies in.
    fn plugin_folder(&self, install: &RecordedInstall, install_path: &Path) -> Option<PathBuf> {
        confined_folder(
            install.unconfirmed_cache.as_deref().unwrap_or(&self.cache),
            install_path,
        )
    }

    fn marketplace_clone(&self, location: &Path) -> Option<PathBuf> {
        let clones = self.path(self.spec.marketplace_clones.as_deref()?);
        is_real_folder(&clones)
            .then(|| confined_folder(&clones, location))
            .flatten()
    }
}

/// The folder `path` names, when it is absolute, lies strictly below `base` (as written, or
/// below the resolved `base`), and every folder on the way is a real folder; `None` otherwise.
fn confined_folder(base: &Path, path: &Path) -> Option<PathBuf> {
    if !path.is_absolute()
        || path.components().any(|component| {
            !matches!(
                component,
                Component::Normal(_) | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return None;
    }
    let resolved = fs::canonicalize(base).ok();
    let relative = path
        .strip_prefix(base)
        .ok()
        .or_else(|| path.strip_prefix(resolved.as_ref()?).ok())?;
    let folder = base.join(relative);
    crate::filesystem::confinement::validate_existing_ancestors(base, &folder).ok()?;
    is_real_folder(&folder).then_some(folder)
}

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

/// Every member of the plugin `folder`, of every kind: harnesses that read the same folder
/// (Claude Code, and Cursor and Amp through its cache) load different kinds from it, so the
/// cache keeps them all and each harness picks its own. This pass's read (`next`) comes first,
/// then the last observation's (`previous`), each only while the folder's entries kept their
/// stamps.
fn plugin_members(
    folder: &Path,
    previous: &HashMap<PathBuf, CachedPlugin>,
    next: &mut HashMap<PathBuf, CachedPlugin>,
) -> Vec<FolderMember> {
    let Some(tree) = tree_stamps(folder) else {
        return Vec::new();
    };
    if let Some(cached) = next.get(folder).filter(|cached| cached.tree == tree) {
        return cached.members.clone();
    }
    let members = match previous.get(folder) {
        Some(cached) if cached.tree == tree => cached.members.clone(),
        _ => read_plugin_members(folder, &tree),
    };
    next.insert(
        folder.to_path_buf(),
        CachedPlugin {
            tree,
            members: members.clone(),
        },
    );
    members
}

fn entry_checks() -> EntryChecks {
    EntryChecks::new(
        BundleLimits::STANDARD,
        EntryOptions {
            skip_version_control: true,
        },
    )
}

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

/// Reads a plugin folder's members of every kind and digests each, as an install of that member
/// would ([`crate::folder_import::read_upstream`] over the member's files).
///
/// The members come from the file list in `tree` and the plugin's manifest; only each member's
/// own folder or file is read. Nothing is read when the folder's entries do not pass the bundle
/// checks, and a member that changed while it was read so that something was left out counts
/// as not provided.
fn read_plugin_members(folder: &Path, tree: &Stamps) -> Vec<FolderMember> {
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
    let Ok(contents) = crate::marketplace::plugin::plugin_contents(&files, None) else {
        return Vec::new();
    };
    let namespace = manifest_name(&files);
    let plugin_name = folder
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("plugin");
    contents
        .members
        .into_iter()
        .filter_map(|(path, kind)| {
            let name = path
                .as_ref()
                .and_then(|path| path.as_str().rsplit('/').next())
                .unwrap_or(plugin_name);
            let files = read_member(folder, path.as_ref())?;
            let bundle = crate::folder_import::read_upstream(kind, name, &files).ok()?;
            Some(FolderMember {
                kind,
                path: path.map(|path| path.to_string()),
                digest: bundle.digest,
                name: bundle.name,
                namespace: namespace.clone(),
            })
        })
        .collect()
}

/// The `name` in the plugin's manifest, Codex's own manifest first: the namespace a harness
/// gives the plugin's skills (`<name>:<skill>`).
fn manifest_name(files: &[UpstreamFile]) -> Option<String> {
    let [claude, codex, cursor] = crate::marketplace::plugin::HARNESS_PLUGIN_MANIFESTS;
    [codex, claude, cursor, "plugin.json"]
        .iter()
        .find_map(|manifest| {
            let file = files.iter().find(|file| file.path == *manifest)?;
            let value: serde_json::Value = serde_json::from_slice(&file.content).ok()?;
            value
                .get("name")?
                .as_str()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
        })
}

fn read_member(folder: &Path, path: Option<&UpstreamPath>) -> Option<Vec<UpstreamFile>> {
    let read = |root: &Path| {
        let mut checks = entry_checks();
        let Ok(Ok(read)) = crate::discovery::bundle::read_checked_bundle(root, &mut checks) else {
            return None;
        };
        count_plugin_file_reads(read.len());
        nothing_left_out(&checks).then(|| {
            read.into_iter()
                .map(|file| UpstreamFile {
                    path: file.manifest.relative_path,
                    content: file.content,
                    executable: file.manifest.executable,
                })
                .collect::<Vec<_>>()
        })
    };
    if let Some(path) = path {
        return read(&folder.join(path.as_str()));
    }
    // Each entry at the root on its own, so a harness marker is never read.
    let mut files = Vec::new();
    for entry in fs::read_dir(folder).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        if is_harness_marker(&name) || crate::bundle_entries::is_version_control(&name) {
            continue;
        }
        let file_type = entry.file_type().ok()?;
        if !file_type.is_dir() && !file_type.is_file() {
            return None;
        }
        let name = name.to_str()?;
        let read = read(&entry.path())?;
        if file_type.is_dir() {
            files.extend(read.into_iter().map(|mut file| {
                file.path = format!("{name}/{}", file.path);
                file
            }));
        } else {
            files.extend(read);
        }
    }
    Some(crate::marketplace::plugin::plugin_member_files(
        &files, None,
    ))
}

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
/// read is left out, so a plugin Kitling could not confirm there never provides its Target.
fn project_enablement(
    plugins: &HarnessPlugins,
    projects: &[Project],
    parse: impl Fn(&[u8]) -> Option<Enablement>,
) -> BTreeMap<PathBuf, Enablement> {
    projects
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
                enabled.extend(parsed?);
            }
            Some((PathBuf::from(&project.path), enabled))
        })
        .collect()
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

fn repository_identity(url: &str) -> Option<String> {
    domain::upstream::SourceUrl::parse(url)
        .ok()
        .map(|url| url.identity())
}

#[cfg(test)]
mod tests;
