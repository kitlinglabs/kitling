//! Publishing a Skill into the user's local clone of a marketplace repository.
//!
//! A marketplace Kitling creates is one repository that is also one plugin (the bundle layout):
//! Skills live in `skills/<name>/` and each harness's manifest points at them. A repository
//! that already lists plugins in their own folders keeps that layout: a Skill becomes a plugin
//! folder of its own and an entry in each catalog. Kitling never restructures a repository
//! ([`layout_of`]).
//!
//! Every write is planned and checked before the first one ([`plan_publish`],
//! [`create_bundle`]); [`apply`] then writes the plan. Kitling owns only the Skill's own folder:
//! it replaces or empties nothing else, and changes a manifest only by setting `version` and a
//! catalog only by appending an entry. A catalog that is not a JSON object is refused, never
//! replaced. Kitling never runs a git command that writes: commit, push and pull request stay
//! with the user ([`git_status_of`] reads what is waiting).

use std::path::{Path, PathBuf};

use domain::identifiers::BundleDigest;
use domain::library::ProjectChange;
use domain::resource::ResourceFile;
use domain::upstream::SourceUrl;
use engine::marketplace::{PluginSource, catalog_flags};
use engine::publication::OnChangedThere;
use serde_json::{Value, json};

use crate::bundle_entries::{BundleLimits, EntryChecks, EntryOptions, SkipReason};
use crate::discovery::bundle::read_checked_bundle;
use crate::error::HarnessError;
use crate::filesystem::confinement::{
    ensure_parent_directories, read_record, remove_confined_file, replace_file_atomically_as,
    safe_relative, validate_existing_ancestors, validate_root,
};
use crate::fingerprint::sha256;
use crate::marketplace::catalog::{CATALOG_FILES, catalog_harness, parse_catalog_for};
use crate::project_ownership::{Untracked, git_config, git_status};

/// Largest catalog or manifest read, in bytes (1 MiB, as the marketplace reader's cap).
const MAX_RECORD_BYTES: u64 = 1024 * 1024;

/// The version a new manifest starts at.
const FIRST_VERSION: &str = "1.0.0";

/// Where a bundle's Skills live, and what its manifests name.
const BUNDLE_SKILLS: &str = "skills";

/// The plugin manifests of a bundle (and of a plugin folder), relative to it, whose `version`
/// a publish raises: Claude Code's, Codex's and Cursor's.
const PLUGIN_MANIFESTS: [&str; 3] = [
    ".claude-plugin/plugin.json",
    ".codex-plugin/plugin.json",
    ".cursor-plugin/plugin.json",
];

/// Pi's package manifest at a bundle's root: its `version` is raised only when it is a Pi
/// package (it has a `pi` key), so someone else's `package.json` is never changed.
const PACKAGE_MANIFEST: &str = "package.json";

/// Why nothing was published. Nothing is written for any of them but [`Self::Write`].
#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    /// The folder has no catalog: it becomes a marketplace only when the user says so
    /// ([`create_bundle`]).
    #[error("this repo has no plugin catalog, so it isn't a marketplace yet")]
    NotAMarketplace,
    /// The folder's catalogs are not a layout Kitling can add to; the text says why.
    #[error("this repo has a catalog Kitling can't add to: {0}")]
    Unsupported(String),
    /// The folder already lists plugins, so it is not made a marketplace again.
    #[error("this repo is already a marketplace")]
    AlreadyAMarketplace,
    /// A Skill or marketplace name is not one plain lowercase folder name.
    #[error("{0:?} is not a plain lowercase name")]
    NotAPlainName(String),
    /// A marketplace name claims a known marketplace or a harness maker.
    #[error("{0:?} is a name kept for another marketplace")]
    ReservedName(String),
    /// A catalog or manifest is not a JSON object, or a file could not be read.
    #[error("{} could not be read, or is not a JSON object Kitling can add to", .0.display())]
    Unreadable(PathBuf),
    /// A manifest's `version` is not `major.minor.patch`.
    #[error("{} has a version Kitling can't raise", .0.display())]
    VersionUnreadable(PathBuf),
    /// The Skill's folder differs from what Kitling last published there (or holds someone
    /// else's Skill): it is replaced only when the user asks.
    #[error("{} was changed in the marketplace", .0.display())]
    ChangedThere(PathBuf),
    /// A file a new marketplace would write already holds other bytes.
    #[error("{} is already there with other contents", .0.display())]
    Taken(PathBuf),
    /// The Skill's folder, or a folder on the way to it, is a link.
    #[error("{} is a link, so Kitling won't write through it", .0.display())]
    Linked(PathBuf),
    /// A path left the clone, or a write failed.
    #[error(transparent)]
    Write(#[from] HarnessError),
}

type Result<T> = std::result::Result<T, PublishError>;

/// How a marketplace repository lays out its plugins, which decides where a Skill goes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Layout {
    /// The repository is its one plugin `plugin`: a Skill goes to `skills/<name>/`.
    Bundle { plugin: String },
    /// Each plugin is a folder under `root` (relative to the repository, empty for its root):
    /// a Skill becomes the plugin `<root>/<name>/`.
    PluginPerFolder { root: PathBuf },
    /// No catalog, and the folder is a git clone or empty: it can be made a marketplace.
    None,
    /// Anything else, with why: only remote plugins, an unreadable catalog, or a mix.
    Unsupported(String),
}

/// One file of the Skill: its path inside the Skill's folder, its bytes and its mode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkillFile {
    /// Relative path inside the Skill's folder, such as `SKILL.md` or `scripts/run.sh`.
    pub relative_path: String,
    /// The file's bytes, text or not.
    pub content: Vec<u8>,
    pub executable: bool,
}

/// One planned write, relative to the repository.
#[derive(Clone, Debug, Eq, PartialEq)]
struct PlannedWrite {
    path: PathBuf,
    bytes: Vec<u8>,
    executable: bool,
}

/// Every write and removal one publish makes, computed and checked before anything is written.
#[derive(Clone, Debug, Eq, PartialEq)]
#[must_use = "a plan writes nothing until it is applied"]
pub struct PublishPlan {
    root: PathBuf,
    skill_path: Option<PathBuf>,
    files_digest: Option<BundleDigest>,
    /// The Skill's files.
    files: Vec<PlannedWrite>,
    /// Files of the Skill's folder it no longer has.
    removals: Vec<PathBuf>,
    /// Manifests (new, or with `version` set), then catalogs (an entry appended).
    records: Vec<PlannedWrite>,
}

impl PublishPlan {
    /// The repository the plan writes into.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The Skill's folder, relative to the repository (`skills/<name>`); `None` for a plan that
    /// only makes a marketplace.
    #[must_use]
    pub fn skill_path(&self) -> Option<&Path> {
        self.skill_path.as_deref()
    }

    /// The digest of the Skill's folder as the plan leaves it ([`folder_digest`]), to record
    /// what was published.
    #[must_use]
    pub const fn files_digest(&self) -> Option<&BundleDigest> {
        self.files_digest.as_ref()
    }

    /// Every file the plan writes, relative to the repository, in the order it writes them.
    pub fn writes(&self) -> impl Iterator<Item = &Path> {
        self.files
            .iter()
            .chain(&self.records)
            .map(|write| write.path.as_path())
    }

    /// Every file the plan removes, relative to the repository: only inside the Skill's folder.
    #[must_use]
    pub fn removals(&self) -> &[PathBuf] {
        &self.removals
    }

    /// Whether the plan changes nothing: the marketplace already holds this Skill as it is.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.files.is_empty() && self.removals.is_empty() && self.records.is_empty()
    }
}

/// How the repository at `root` lays out its plugins, read from its three catalogs (Claude
/// Code's, Codex's and Cursor's), each at most 1 MiB, a JSON object, and never read through a
/// link.
///
/// # Errors
///
/// Returns an error when `root` is not an absolute folder, or cannot be listed.
pub fn layout_of(root: &Path) -> Result<Layout> {
    validate_root(root)?;
    let mut catalogs = Vec::new();
    for (folder, file) in CATALOG_FILES {
        let relative = Path::new(folder).join(file);
        match read_json(root, &relative) {
            Ok(Some(value)) => catalogs.push((folder, value)),
            Ok(None) => {}
            Err(_) => {
                return Ok(Layout::Unsupported(format!(
                    "{} could not be read",
                    relative.display()
                )));
            }
        }
    }
    if catalogs.is_empty() {
        return Ok(if root.join(".git").exists() || is_empty_folder(root)? {
            Layout::None
        } else {
            Layout::Unsupported("it isn't a git repository".to_owned())
        });
    }
    let mut layouts = Vec::with_capacity(catalogs.len());
    for (folder, value) in &catalogs {
        layouts.push(catalog_layout(folder, value));
    }
    let first = layouts.swap_remove(0);
    if let Some(other) = layouts.into_iter().find(|layout| *layout != first) {
        return Ok(match (&first, &other) {
            (Layout::Unsupported(_), _) => first,
            (_, Layout::Unsupported(_)) => other,
            _ => Layout::Unsupported("its catalogs list different plugins".to_owned()),
        });
    }
    Ok(first)
}

/// The layout one catalog (`value`, from the catalog folder `folder`) describes.
fn catalog_layout(folder: &str, value: &Value) -> Layout {
    let unsupported = |reason: &str| Layout::Unsupported(reason.to_owned());
    let Ok(catalog) = parse_catalog_for(
        value.to_string().as_bytes(),
        "local",
        catalog_harness(folder),
    ) else {
        return unsupported("its catalog lists no plugins");
    };
    if catalog.unreadable > 0 {
        return unsupported("a plugin in its catalog could not be read");
    }
    if let [plugin] = catalog.plugins.as_slice()
        && plugin.source == PluginSource::Folder(None)
    {
        return Layout::Bundle {
            plugin: plugin.name.as_str().to_owned(),
        };
    }
    let mut parents = Vec::with_capacity(catalog.plugins.len());
    for plugin in &catalog.plugins {
        let PluginSource::Folder(Some(path)) = &plugin.source else {
            return unsupported(match plugin.source {
                PluginSource::Folder(None) => "its catalog mixes the repository with other plugins",
                _ => "its catalog lists plugins from other places",
            });
        };
        let path = Path::new(path.as_str());
        parents.push(path.parent().map(Path::to_path_buf).unwrap_or_default());
    }
    parents.sort();
    parents.dedup();
    match parents.as_slice() {
        [] => Layout::PluginPerFolder {
            root: value
                .pointer("/metadata/pluginRoot")
                .and_then(Value::as_str)
                .and_then(|root| safe_relative(root.trim_start_matches("./")).ok())
                .unwrap_or_else(|| PathBuf::from("plugins")),
        },
        [root] => Layout::PluginPerFolder { root: root.clone() },
        _ => unsupported("its plugins live in more than one folder"),
    }
}

/// Plans publishing the Skill `skill` (its `files`) into the repository at `root`, laid out as
/// `layout`. Nothing is written.
///
/// `recorded` is the digest of the Skill's folder as Kitling last published it (`None` for a
/// first publish). A folder that differs from it, or holds other files on a first publish, is
/// changed there: it is refused unless `on_changed` is [`OnChangedThere::Replace`]. When the
/// Skill's files change, the patch `version` of every manifest is raised, so harnesses that
/// cache a plugin by version see the update.
///
/// # Errors
///
/// Returns a [`PublishError`] when the layout is not one Kitling adds to, a name is not plain, a
/// path leaves the clone or passes through a link, a catalog or manifest is not a JSON object, a
/// version cannot be raised, or the folder was changed there.
pub fn plan_publish(
    root: &Path,
    layout: &Layout,
    skill: &str,
    files: &[SkillFile],
    recorded: Option<&BundleDigest>,
    on_changed: OnChangedThere,
) -> Result<PublishPlan> {
    validate_root(root)?;
    let skill = plain_name(skill)?;
    let (plugin_folder, skill_path) = match layout {
        Layout::Bundle { .. } => (PathBuf::new(), Path::new(BUNDLE_SKILLS).join(skill)),
        Layout::PluginPerFolder { root: plugins } => {
            let plugin = plugins.join(skill);
            let skill_path = plugin.join(BUNDLE_SKILLS).join(skill);
            (plugin, skill_path)
        }
        Layout::None => return Err(PublishError::NotAMarketplace),
        Layout::Unsupported(reason) => return Err(PublishError::Unsupported(reason.clone())),
    };
    let skill_folder = root.join(&skill_path);
    linked(validate_existing_ancestors(root, &skill_folder))?;
    let mut planned = Vec::with_capacity(files.len());
    for file in files {
        let relative = safe_relative(&file.relative_path)?;
        let target = skill_folder.join(&relative);
        linked(validate_existing_ancestors(root, &target))?;
        if std::fs::symlink_metadata(&target).is_ok_and(|metadata| !metadata.is_file()) {
            return Err(PublishError::Unreadable(target));
        }
        planned.push(PlannedWrite {
            path: skill_path.join(relative),
            bytes: file.content.clone(),
            executable: file.executable,
        });
    }
    let digest = BundleDigest::of_manifest(
        &files
            .iter()
            .map(|file| manifest_entry(&file.relative_path, &file.content, file.executable))
            .collect::<Vec<_>>(),
    );
    let existing = read_folder(root, &skill_path)?;
    let mut removals = Vec::new();
    let mut writes = planned;
    if let Some(existing) = &existing {
        let current = BundleDigest::of_manifest(
            &existing
                .iter()
                .map(|file| file.manifest.clone())
                .collect::<Vec<_>>(),
        );
        if current == digest {
            writes.clear();
        } else if recorded != Some(&current) && on_changed == OnChangedThere::Refuse {
            return Err(PublishError::ChangedThere(skill_folder));
        } else {
            writes.retain(|write| {
                !existing.iter().any(|file| {
                    skill_path.join(&file.manifest.relative_path) == write.path
                        && file.content == write.bytes
                        && file.manifest.executable == write.executable
                })
            });
            removals = existing
                .iter()
                .map(|file| skill_path.join(&file.manifest.relative_path))
                .filter(|path| {
                    !files
                        .iter()
                        .any(|file| skill_path.join(&file.relative_path) == *path)
                })
                .collect();
        }
    }
    let changed = !writes.is_empty() || !removals.is_empty();
    let mut records = Vec::new();
    if changed {
        records.extend(versions(root, layout, &plugin_folder, skill)?);
    }
    if let Layout::PluginPerFolder { root: plugins } = layout {
        records.extend(catalog_entries(root, plugins, skill)?);
    }
    Ok(PublishPlan {
        root: root.to_path_buf(),
        skill_path: Some(skill_path),
        files_digest: Some(digest),
        files: writes,
        removals,
        records,
    })
}

/// The manifests a publish that changes the Skill's files writes: every manifest of a bundle
/// with its `version` raised, or a plugin folder's two manifests (new at 1.0.0, or raised).
fn versions(
    root: &Path,
    layout: &Layout,
    plugin_folder: &Path,
    skill: &str,
) -> Result<Vec<PlannedWrite>> {
    let mut manifests = Vec::new();
    match layout {
        Layout::Bundle { .. } => {
            for manifest in PLUGIN_MANIFESTS {
                if let Some(value) = read_json(root, Path::new(manifest))? {
                    manifests.push((PathBuf::from(manifest), value));
                }
            }
            if let Some(value) = read_json(root, Path::new(PACKAGE_MANIFEST))?
                && value.get("pi").is_some()
            {
                manifests.push((PathBuf::from(PACKAGE_MANIFEST), value));
            }
        }
        Layout::PluginPerFolder { .. } => {
            for manifest in &PLUGIN_MANIFESTS[..2] {
                let path = plugin_folder.join(manifest);
                let value = read_json(root, &path)?.unwrap_or_else(|| {
                    let mut value = json!({ "name": skill });
                    if manifest.starts_with(".codex-plugin") {
                        value["skills"] = json!("./skills/");
                    }
                    value
                });
                manifests.push((path, value));
            }
        }
        Layout::None | Layout::Unsupported(_) => {}
    }
    let mut highest: Option<(u64, u64, u64)> = None;
    for (path, value) in &manifests {
        if let Some(version) = value.get("version") {
            let parsed = version
                .as_str()
                .and_then(parse_version)
                .ok_or_else(|| PublishError::VersionUnreadable(path.clone()))?;
            highest = highest.max(Some(parsed));
        }
    }
    let version = highest.map_or_else(
        || FIRST_VERSION.to_owned(),
        |(major, minor, patch)| format!("{major}.{minor}.{}", patch + 1),
    );
    Ok(manifests
        .into_iter()
        .map(|(path, mut value)| {
            value["version"] = Value::from(version.clone());
            record(path, &value)
        })
        .collect())
}

/// The catalog entries that list the plugin `skill` (in the folder `plugins`), one appended to
/// each catalog that exists and does not list it yet.
fn catalog_entries(root: &Path, plugins: &Path, skill: &str) -> Result<Vec<PlannedWrite>> {
    let folder = plugins.join(skill);
    let source = format!("./{}", folder.display());
    let mut records = Vec::new();
    for (catalog_folder, file) in CATALOG_FILES {
        let path = Path::new(catalog_folder).join(file);
        let Some(mut catalog) = read_json(root, &path)? else {
            continue;
        };
        let shape = || PublishError::Unreadable(root.join(&path));
        let bare = catalog
            .pointer("/metadata/pluginRoot")
            .is_some_and(|plugin_root| {
                plugin_root
                    .as_str()
                    .map(|plugin_root| plugin_root.trim_start_matches("./").trim_end_matches('/'))
                    == plugins.to_str()
            });
        let listed = catalog
            .get_mut("plugins")
            .and_then(Value::as_array_mut)
            .ok_or_else(shape)?;
        if listed
            .iter()
            .any(|entry| entry.get("name").and_then(Value::as_str) == Some(skill))
        {
            continue;
        }
        // Bare names only where the catalog already uses them, under its own pluginRoot.
        let uses_bare = bare
            && listed.iter().all(|entry| {
                entry
                    .get("source")
                    .and_then(Value::as_str)
                    .is_some_and(|source| !source.starts_with("./"))
            });
        let short = if uses_bare {
            skill.to_owned()
        } else {
            source.clone()
        };
        listed.push(match catalog_folder {
            ".agents/plugins" => json!({
                "name": skill,
                "source": { "source": "local", "path": source },
                "policy": { "installation": "AVAILABLE", "authentication": "ON_INSTALL" },
                "category": "Productivity",
            }),
            _ => json!({ "name": skill, "source": short }),
        });
        records.push(record(path, &catalog));
    }
    Ok(records)
}

/// Plans making the folder at `root` a marketplace in the bundle layout, named `name` (its
/// folder's name) and owned by `owner` (the clone's `git config user.name`, else the name).
///
/// It writes Claude Code's, Codex's and Cursor's catalog and plugin manifest, and a Pi
/// `package.json` only when the folder has none. The folder is checked first with
/// [`can_make_marketplace`] by whoever offers this.
///
/// # Errors
///
/// Refuses a folder that already lists plugins, a name that is not plain or is kept for another
/// marketplace, and a file it would write that already holds other bytes.
pub fn create_bundle(root: &Path, name: &str, owner: &str) -> Result<PublishPlan> {
    validate_root(root)?;
    let name = plain_name(name)?;
    let identity = origin_identity(root).unwrap_or_default();
    if !catalog_flags(name, &identity).is_empty() {
        return Err(PublishError::ReservedName(name.to_owned()));
    }
    match layout_of(root)? {
        Layout::None => {}
        Layout::Bundle { .. } | Layout::PluginPerFolder { .. } => {
            return Err(PublishError::AlreadyAMarketplace);
        }
        Layout::Unsupported(reason) => return Err(PublishError::Unsupported(reason)),
    }
    let owner = match owner.trim() {
        "" => name,
        owner => owner,
    };
    let mut records = Vec::new();
    for (path, value) in bundle_files(name, owner) {
        let target = root.join(path);
        linked(validate_existing_ancestors(root, &target))?;
        let bytes = pretty(&value);
        match read_record(&target, MAX_RECORD_BYTES) {
            Ok(None) => records.push(PlannedWrite {
                path: PathBuf::from(path),
                bytes,
                executable: false,
            }),
            // Someone's own package.json stays as it is; Pi then installs through Kitling.
            Ok(Some(_)) if path == PACKAGE_MANIFEST => {}
            Ok(Some(existing)) if existing == bytes => {}
            Ok(Some(_)) | Err(_) => return Err(PublishError::Taken(target)),
        }
    }
    Ok(PublishPlan {
        root: root.to_path_buf(),
        skill_path: None,
        files_digest: None,
        files: Vec::new(),
        removals: Vec::new(),
        records,
    })
}

/// The files of a new bundle named `name`, owned by `owner`, in the order they are written.
fn bundle_files(name: &str, owner: &str) -> [(&'static str, Value); 7] {
    [
        (
            ".claude-plugin/marketplace.json",
            json!({ "name": name, "owner": { "name": owner },
                    "plugins": [{ "name": name, "source": "./" }] }),
        ),
        (
            ".claude-plugin/plugin.json",
            json!({ "name": name, "version": FIRST_VERSION }),
        ),
        (
            ".agents/plugins/marketplace.json",
            json!({ "name": name, "interface": { "displayName": name },
                    "plugins": [{ "name": name,
                                  "source": { "source": "url", "url": "./" },
                                  "policy": { "installation": "AVAILABLE",
                                              "authentication": "ON_INSTALL" },
                                  "category": "Productivity" }] }),
        ),
        (
            ".codex-plugin/plugin.json",
            json!({ "name": name, "version": FIRST_VERSION, "skills": "./skills/" }),
        ),
        (
            ".cursor-plugin/marketplace.json",
            json!({ "name": name, "plugins": [{ "name": name, "source": "./" }] }),
        ),
        (
            ".cursor-plugin/plugin.json",
            json!({ "name": name, "version": FIRST_VERSION, "skills": "./skills/" }),
        ),
        (
            PACKAGE_MANIFEST,
            json!({ "name": name, "version": FIRST_VERSION, "private": true,
                    "keywords": ["pi-package"], "pi": { "skills": ["./skills"] } }),
        ),
    ]
}

/// Writes `plan`, and returns every path written or removed for the user to review.
///
/// The Skill's files are written first (each atomically), then the removals inside its folder,
/// then manifests, then catalogs.
///
/// # Errors
///
/// Returns [`PublishError::Write`] when a write fails or would pass through a link; what was
/// written before it stays.
pub fn apply(plan: &PublishPlan) -> Result<Vec<PathBuf>> {
    let root = &plan.root;
    let mut touched = Vec::new();
    for write in &plan.files {
        touched.push(write_one(root, write)?);
    }
    for removal in &plan.removals {
        let path = root.join(removal);
        remove_confined_file(root, &path)?;
        touched.push(path);
    }
    for write in &plan.records {
        touched.push(write_one(root, write)?);
    }
    Ok(touched)
}

fn write_one(root: &Path, write: &PlannedWrite) -> Result<PathBuf> {
    let path = root.join(&write.path);
    ensure_parent_directories(root, &path)?;
    replace_file_atomically_as(root, &path, &write.bytes, write.executable, || true)?;
    Ok(path)
}

/// The digest of the folder at `path`, the same one the Library stores for a Revision's files;
/// `None` when there is no folder.
///
/// # Errors
///
/// Returns an error when `path` is a link or not a folder, or its files cannot be read within
/// the bundle limits.
pub fn folder_digest(path: &Path) -> Result<Option<BundleDigest>> {
    let Some(parent) = path.parent() else {
        return Err(PublishError::Unreadable(path.to_path_buf()));
    };
    let Some(name) = path.file_name() else {
        return Err(PublishError::Unreadable(path.to_path_buf()));
    };
    Ok(read_folder(parent, Path::new(name))?.map(|files| {
        BundleDigest::of_manifest(
            &files
                .into_iter()
                .map(|file| file.manifest)
                .collect::<Vec<_>>(),
        )
    }))
}

/// The files of the folder `relative` under `root`, as the Library reads a Skill folder
/// (version-control folders left out); `None` when there is no folder.
fn read_folder(
    root: &Path,
    relative: &Path,
) -> Result<Option<Vec<domain::discovery::DiscoveryFile>>> {
    let path = root.join(relative);
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(PublishError::Unreadable(path)),
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(PublishError::Linked(path));
        }
        Ok(metadata) if !metadata.is_dir() => return Err(PublishError::Unreadable(path)),
        Ok(_) => {}
    }
    let mut checks = EntryChecks::new(
        BundleLimits::STANDARD,
        EntryOptions {
            skip_version_control: true,
        },
    );
    match read_checked_bundle(&path, &mut checks)? {
        // A link inside the folder is never written through or counted, nor is a file over
        // the limits.
        Ok(_)
            if checks
                .skipped()
                .iter()
                .any(|entry| matches!(entry.reason, SkipReason::Symlink | SkipReason::Special)) =>
        {
            Err(PublishError::Linked(path))
        }
        Ok(_)
            if checks
                .skipped()
                .iter()
                .any(|entry| entry.reason == SkipReason::Oversized) =>
        {
            Err(PublishError::Unreadable(path))
        }
        Ok(files) => Ok(Some(files)),
        Err(_) => Err(PublishError::Unreadable(path)),
    }
}

/// What git reports waiting to commit in `folder`, untracked files included.
///
/// `folder` is relative to the clone at `root`; untracked files count, so a newly added Skill
/// shows as waiting. Read-only; empty outside a repository or when git cannot run.
#[must_use]
pub fn git_status_of(root: &Path, folder: &Path) -> Vec<ProjectChange> {
    git_status(root, &[root.join(folder)], Untracked::Listed)
}

/// The identity (host and owner/repository) of the clone's `origin` remote, normalised as
/// [`domain::upstream::ProposedSource`] identities are; `None` without one Kitling accepts.
#[must_use]
pub fn origin_identity(root: &Path) -> Option<String> {
    let url = git_config(root, "remote.origin.url")?;
    SourceUrl::parse(&url).ok().map(|url| url.identity())
}

/// The clone's `git config user.name`, which names a new marketplace's owner.
#[must_use]
pub fn git_user_name(root: &Path) -> Option<String> {
    git_config(root, "user.name")
}

/// Whether the folder at `root` may be made a marketplace (Make it a marketplace).
///
/// It may when it is empty, or a git repository holding nothing but `README*`, `LICENSE*`,
/// `.gitignore`, `.github/` and `skills/`. Any other repository has other code, so it is offered
/// as a Project instead.
///
/// # Errors
///
/// Returns an error when `root` is not an absolute folder or cannot be listed.
pub fn can_make_marketplace(root: &Path) -> Result<bool> {
    validate_root(root)?;
    let mut repository = false;
    for entry in std::fs::read_dir(root).map_err(|_| PublishError::Unreadable(root.into()))? {
        let entry = entry.map_err(|_| PublishError::Unreadable(root.into()))?;
        let kind = entry
            .file_type()
            .map_err(|_| PublishError::Unreadable(entry.path()))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Ok(false);
        };
        let upper = name.to_ascii_uppercase();
        let allowed = match name {
            ".git" => {
                repository = true;
                !kind.is_symlink()
            }
            ".DS_Store" | ".gitignore" => kind.is_file(),
            ".github" | BUNDLE_SKILLS => kind.is_dir(),
            _ => {
                kind.is_file()
                    && ["README", "LICENSE", "LICENCE"]
                        .iter()
                        .any(|prefix| upper.starts_with(prefix))
            }
        };
        if !allowed {
            return Ok(false);
        }
    }
    Ok(repository || is_empty_folder(root)?)
}

/// Whether `root` holds nothing (Finder's `.DS_Store` aside).
fn is_empty_folder(root: &Path) -> Result<bool> {
    let mut entries =
        std::fs::read_dir(root).map_err(|_| PublishError::Unreadable(root.to_path_buf()))?;
    Ok(entries.all(|entry| entry.is_ok_and(|entry| entry.file_name() == ".DS_Store")))
}

/// The JSON object at `relative` under `root`, `None` when the file does not exist. Never read
/// through a link, and at most [`MAX_RECORD_BYTES`].
fn read_json(root: &Path, relative: &Path) -> Result<Option<Value>> {
    let path = root.join(relative);
    let shape = || PublishError::Unreadable(path.clone());
    validate_existing_ancestors(root, &path).map_err(|_| shape())?;
    let bytes = match read_record(&path, MAX_RECORD_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        Err(_) => return Err(shape()),
    };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(value @ Value::Object(_)) => Ok(Some(value)),
        _ => Err(shape()),
    }
}

/// A manifest or catalog write of `value`, as pretty JSON with a final newline.
fn record(path: PathBuf, value: &Value) -> PlannedWrite {
    PlannedWrite {
        path,
        bytes: pretty(value),
        executable: false,
    }
}

fn pretty(value: &Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(value).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

/// The Library's manifest entry for one file: its digest and mode bind the folder's digest.
fn manifest_entry(relative_path: &str, content: &[u8], executable: bool) -> ResourceFile {
    ResourceFile {
        relative_path: relative_path.to_owned(),
        digest: sha256(content),
        size: u64::try_from(content.len()).unwrap_or(u64::MAX),
        media_type: String::new(),
        executable,
    }
}

/// `major.minor.patch`, each a number.
fn parse_version(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.split('.').map(|part| part.parse::<u64>().ok());
    let parsed = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(parsed)
}

/// A link on the way is [`PublishError::Linked`]; any other check failure as it is.
fn linked(checked: crate::error::Result<()>) -> Result<()> {
    checked.map_err(|error| match error {
        HarnessError::SymbolicLink(path) => PublishError::Linked(path),
        other => PublishError::Write(other),
    })
}

/// A plugin, Skill or marketplace name: lowercase ASCII letters, digits, `-`, `_` or `.`, not
/// starting with a dot, so it is one plain folder name in every harness.
fn plain_name(name: &str) -> Result<&str> {
    let plain = !name.is_empty()
        && !name.starts_with('.')
        && name.len() <= 64
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'.')
        });
    if plain {
        Ok(name)
    } else {
        Err(PublishError::NotAPlainName(name.to_owned()))
    }
}

#[cfg(test)]
mod tests;
