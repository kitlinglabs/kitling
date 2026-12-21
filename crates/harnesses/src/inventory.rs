use std::{
    collections::{BTreeMap, HashMap},
    env,
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, RwLock},
};

use domain::{
    harness::HarnessId,
    installation::{
        HarnessSummary, HarnessSummaryStatus, HarnessTarget, InstallationStatus,
        ResourceInstallRoots,
    },
    library::{LibrarySnapshot, Project},
    resource::{NativeSourceRef, ResourceKind, Scope, SourceStatus},
};

use crate::spec::registry::HarnessRegistry;
use crate::spec::resolve::ResolvedRoot;
use crate::spec::spec;

/// A path harness detection depends on, and what about it matters.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DetectionWatchRoot {
    pub path: PathBuf,
    pub watch: DetectionWatch,
}

/// What about a [`DetectionWatchRoot`] can change detection.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum DetectionWatch {
    /// Whether it exists: a configuration folder, an executable, an app bundle.
    Presence,
    /// Which entries the folder holds: a Node version manager's version folders, or an editor's
    /// extensions folder, gain an entry when a version or an extension is installed.
    Entries,
}

impl DetectionWatchRoot {
    #[must_use]
    pub const fn presence(path: PathBuf) -> Self {
        Self {
            path,
            watch: DetectionWatch::Presence,
        }
    }

    #[must_use]
    pub const fn entries(path: PathBuf) -> Self {
        Self {
            path,
            watch: DetectionWatch::Entries,
        }
    }
}

#[must_use]
pub fn supported_harnesses() -> Vec<HarnessId> {
    HarnessRegistry::current().harnesses().collect()
}

/// Each harness's primary configuration folder, with the executables its `[detect]` names.
///
/// Hermetic sandboxes stub those commands for the harnesses whose folders they set up, so
/// strict install detection counts them installed.
#[must_use]
pub fn detect_commands(environment: &HarnessEnvironment) -> Vec<(PathBuf, &'static [String])> {
    supported_harnesses()
        .into_iter()
        .filter_map(|harness| {
            let spec = spec(harness);
            spec.configuration_root(environment)
                .map(|root| (root.to_path_buf(), spec.detect.commands.as_slice()))
        })
        .collect()
}

/// Resolved native configuration locations for the current process.
///
/// Roots are resolved once from the `roots` table of every spec in a [`HarnessRegistry`], keyed by
/// spec id and root name.
///
/// Equality compares the plugin name by value, not by which clones share it.
#[derive(Clone, Debug)]
pub struct HarnessEnvironment {
    pub(crate) home_dir: Option<PathBuf>,
    roots: BTreeMap<String, BTreeMap<String, ResolvedRoot>>,
    managed: ManagedRoot,
    plugin_name: SharedPluginName,
}

impl PartialEq for HarnessEnvironment {
    fn eq(&self, other: &Self) -> bool {
        self.home_dir == other.home_dir
            && self.roots == other.roots
            && self.managed == other.managed
            && self.plugin_name() == other.plugin_name()
    }
}

impl Eq for HarnessEnvironment {}

#[derive(Clone, Debug)]
struct SharedPluginName(Arc<RwLock<String>>);

impl Default for SharedPluginName {
    fn default() -> Self {
        Self::new(engine::plugin_name::DEFAULT_PREFIX.to_owned())
    }
}

impl SharedPluginName {
    fn new(name: String) -> Self {
        Self(Arc::new(RwLock::new(name)))
    }

    fn get(&self) -> String {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set(&self, name: String) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = name;
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum ManagedRoot {
    None,
    System,
    #[cfg(test)]
    Folder(PathBuf),
}

impl HarnessEnvironment {
    /// Resolves the native harness homes from the process environment. A
    /// `KITLING_HARNESS_HOME` override keeps packaged-app verification and managed deployments
    /// isolated from the interactive user's real harness files.
    #[must_use]
    pub fn from_current_process() -> Self {
        refuse_in_unit_tests();
        let registry = HarnessRegistry::current();
        if let Some(home_dir) = environment_path("KITLING_HARNESS_HOME") {
            return Self::resolve_with(registry, Some(home_dir), None);
        }
        let mut environment =
            Self::resolve_with(registry, environment_path("HOME"), Some(&environment_path));
        environment.managed = ManagedRoot::System;
        environment
    }

    /// Reads managed settings from `folder` instead of the system folder, for every harness
    /// that reads them: a fixture under a test's scratch folder. Only this crate's tests can
    /// set one, so no shipped caller can point managed settings elsewhere.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_managed_root(mut self, folder: impl Into<PathBuf>) -> Self {
        self.managed = ManagedRoot::Folder(folder.into());
        self
    }

    pub(crate) fn managed_root(&self, system: Option<&str>) -> Option<PathBuf> {
        match &self.managed {
            ManagedRoot::None => None,
            ManagedRoot::System => system.map(PathBuf::from),
            #[cfg(test)]
            ManagedRoot::Folder(folder) => Some(folder.clone()),
        }
    }

    /// The folder that stands in for the Trash in a hermetic environment (a fixture home, or the
    /// `KITLING_HARNESS_HOME` the verify sandbox sets): `.Trash` under its home, so only the
    /// process's real environment ever reaches the person's own Trash. `None` for that real
    /// environment, which uses the system Trash. Every hermetic environment has a home.
    #[must_use]
    pub fn sandbox_trash_folder(&self) -> Option<PathBuf> {
        if self.managed == ManagedRoot::System {
            return None;
        }
        self.home_dir.as_ref().map(|home| home.join(".Trash"))
    }

    #[must_use]
    pub fn for_home(home_dir: impl Into<PathBuf>) -> Self {
        Self::resolve(HarnessRegistry::current(), home_dir)
    }

    #[must_use]
    pub fn resolve(registry: &HarnessRegistry, home_dir: impl Into<PathBuf>) -> Self {
        Self::resolve_with(registry, Some(home_dir.into()), None)
    }

    fn resolve_with(
        registry: &HarnessRegistry,
        home_dir: Option<PathBuf>,
        lookup: Option<crate::spec::resolve::EnvLookup<'_>>,
    ) -> Self {
        let roots = registry
            .specs()
            .map(|spec| {
                let resolved = spec
                    .roots
                    .iter()
                    .filter_map(|(name, root)| {
                        crate::spec::resolve::resolve_root(root, home_dir.as_deref(), lookup)
                            .map(|path| (name.clone(), path))
                    })
                    .collect();
                (spec.id.clone(), resolved)
            })
            .collect();
        Self {
            home_dir,
            roots,
            managed: ManagedRoot::None,
            plugin_name: SharedPluginName::default(),
        }
    }

    /// Sets Kitling's prefix to `name`; `None`, or a name
    /// [`engine::plugin_name::valid_plugin_name`] refuses, is the default,
    /// [`engine::plugin_name::DEFAULT_PREFIX`].
    ///
    /// The prefix names Kitling's own plugin: its folder is `skills/<name>` and its manifest
    /// carries `name`. Every other user Target carries it too
    /// ([`domain::installation::ResourceInstallRoots::name_prefix`]), so what Kitling delivers
    /// there is named `<name>-<slug>` ([`crate::delivered_name`]).
    ///
    /// The result no longer shares its name with `self`'s other clones: renaming one of them
    /// ([`Self::rename_plugin`]) leaves it alone.
    #[must_use]
    pub fn with_plugin_name(mut self, name: Option<String>) -> Self {
        self.plugin_name = SharedPluginName::new(Self::valid_plugin_name(name));
        self
    }

    /// Renames Kitling's own plugin in this environment and every clone of it (but not those
    /// [`Self::with_plugin_name`] made since), as [`Self::with_plugin_name`] names it: what
    /// delivers through any of them from now on uses `name`. It moves nothing already
    /// delivered; reconciling the harnesses does.
    pub fn rename_plugin(&self, name: Option<String>) {
        self.plugin_name.set(Self::valid_plugin_name(name));
    }

    fn valid_plugin_name(name: Option<String>) -> String {
        name.filter(|name| engine::plugin_name::valid_plugin_name(name))
            .unwrap_or_else(|| engine::plugin_name::DEFAULT_PREFIX.to_owned())
    }

    /// Kitling's prefix, which is also its plugin's name ([`Self::with_plugin_name`]).
    #[must_use]
    pub fn plugin_name(&self) -> String {
        self.plugin_name.get()
    }

    pub(crate) fn root(&self, spec_id: &str, name: &str) -> Option<&Path> {
        if name == crate::spec::HOME_ROOT {
            return self.home_dir.as_deref();
        }
        self.roots
            .get(spec_id)
            .and_then(|roots| roots.get(name))
            .map(|root| root.path.as_path())
    }

    #[cfg(test)]
    pub(crate) fn set_root_for_test(&mut self, harness: HarnessId, name: &str, path: PathBuf) {
        self.roots
            .entry(harness.wire_value().to_owned())
            .or_default()
            .insert(
                name.to_owned(),
                ResolvedRoot {
                    path,
                    from_env: None,
                },
            );
    }

    #[must_use]
    pub fn configuration_root(&self, harness: HarnessId) -> Option<&Path> {
        spec(harness).configuration_root(self)
    }

    #[must_use]
    pub fn configuration_root_variable(&self, harness: HarnessId) -> Option<&str> {
        self.roots
            .get(harness.wire_value())
            .and_then(|roots| roots.get(crate::spec::PRIMARY_ROOT))
            .and_then(|root| root.from_env.as_deref())
    }

    /// The settings file holding `harness`'s MCP servers ([`crate::spec::McpClientSpec`]): the
    /// first candidate that exists, else the file a new setup creates. `None` when the harness
    /// has no MCP setup, or its folder can't be found.
    #[must_use]
    pub fn mcp_settings_path(&self, harness: HarnessId) -> Option<PathBuf> {
        let settings = &spec(harness).mcp_client.as_ref()?.settings;
        let folder = if settings.beside_default_root
            && self.configuration_root_variable(harness).is_none()
        {
            self.home_dir()?
        } else {
            self.configuration_root(harness)?
        };
        Some(
            settings
                .files
                .iter()
                .map(|file| folder.join(file))
                .find(|path| path.is_file())
                .unwrap_or_else(|| folder.join(settings.new_file())),
        )
    }

    #[must_use]
    pub fn home_dir(&self) -> Option<&Path> {
        self.home_dir.as_deref()
    }

    #[must_use]
    pub fn spelled_from_home(&self, path: &Path) -> String {
        self.home_dir
            .as_deref()
            .and_then(|home| path.strip_prefix(home).ok())
            .map_or_else(
                || path.display().to_string(),
                |relative| format!("~/{}", relative.display()),
            )
    }

    #[must_use]
    pub fn user_discovery_roots(&self, harness: HarnessId) -> Vec<PathBuf> {
        spec(harness).user_discovery_roots(self)
    }

    /// Returns native activation roots to watch, including roots that do not exist yet.
    ///
    /// These roots are deliberately broader than discovery roots: a missing primary root must
    /// still be watched so creating it can activate the harness, while discovery can also be
    /// active through an existing compatibility root such as `.agents/`.
    #[must_use]
    pub fn user_watch_roots(&self, harness: HarnessId) -> Vec<PathBuf> {
        spec(harness).user_watch_roots(self)
    }

    fn user_targets(&self, harness: HarnessId) -> Vec<crate::spec::policy::UserTarget> {
        spec(harness).user_targets(self)
    }

    pub(crate) fn user_configuration_exists(&self, harness: HarnessId) -> bool {
        spec(harness).user_configuration_exists(self)
    }

    /// Whether `harness` is strictly installed on this Mac (binary, `.app` bundle, IDE extension,
    /// explicit config env override, or config dir for custom specs without `[detect]`).
    #[must_use]
    pub fn is_installed(&self, harness: HarnessId) -> bool {
        spec(harness).is_installed(self)
    }

    /// Paths whose changes can alter harness detection across all supported harnesses.
    #[must_use]
    pub fn detection_watch_roots(&self) -> Vec<DetectionWatchRoot> {
        let mut roots: Vec<DetectionWatchRoot> = supported_harnesses()
            .into_iter()
            .flat_map(|harness| spec(harness).detection_watch_roots(self))
            .collect();
        roots.sort();
        roots.dedup();
        roots
    }

    const fn uses_system_roots(&self) -> bool {
        matches!(self.managed, ManagedRoot::System)
    }

    pub(crate) fn has_explicit_configuration_root(&self, spec_id: &str) -> bool {
        self.roots
            .get(spec_id)
            .and_then(|roots| roots.get(crate::spec::PRIMARY_ROOT))
            .and_then(|root| root.from_env.as_deref())
            .is_some()
    }

    pub(crate) fn has_installed_command(&self, command: &str) -> bool {
        if self.uses_system_roots() {
            crate::command_path::find_command(
                command,
                env::var_os("PATH").as_deref(),
                self.home_dir.as_deref(),
            )
            .is_some()
        } else {
            self.home_dir.as_deref().is_some_and(|home| {
                crate::command_path::find_command_in_home(command, home).is_some()
            })
        }
    }

    /// Where `command` may appear, and the version managers' version folders, whose entries
    /// change when a Node version is installed.
    pub(crate) fn command_watch_paths(&self, command: &str) -> Vec<DetectionWatchRoot> {
        let path = self
            .uses_system_roots()
            .then(|| env::var_os("PATH"))
            .flatten();
        let mut paths: Vec<DetectionWatchRoot> = crate::command_path::candidate_paths(
            command,
            path.as_deref(),
            self.home_dir.as_deref(),
            self.uses_system_roots(),
        )
        .into_iter()
        .map(DetectionWatchRoot::presence)
        .collect();
        if let Some(home) = self.home_dir.as_deref() {
            paths.extend(
                crate::command_path::node_version_folders(home)
                    .into_iter()
                    .map(DetectionWatchRoot::entries),
            );
        }
        paths
    }

    pub(crate) fn app_watch_paths(&self, app_bundle: &str) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if self.uses_system_roots() {
            paths.push(Path::new("/Applications").join(app_bundle));
        }
        if let Some(home) = self.home_dir.as_deref() {
            paths.push(home.join("Applications").join(app_bundle));
        }
        paths
    }

    pub(crate) fn has_installed_app(&self, app_bundle: &str) -> bool {
        self.app_watch_paths(app_bundle)
            .into_iter()
            .any(|path| path.is_dir())
    }

    pub(crate) fn extension_watch_dirs(&self) -> Vec<PathBuf> {
        let Some(home) = self.home_dir.as_deref() else {
            return Vec::new();
        };
        [
            ".vscode/extensions",
            ".vscode-insiders/extensions",
            ".cursor/extensions",
        ]
        .into_iter()
        .map(|relative| home.join(relative))
        .collect()
    }

    pub(crate) fn has_installed_extension(&self, prefix: &str) -> bool {
        let expected = prefix.to_ascii_lowercase();
        self.extension_watch_dirs().into_iter().any(|dir| {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                return false;
            };
            entries.filter_map(Result::ok).any(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.to_ascii_lowercase().starts_with(&expected))
                    && entry.path().is_dir()
            })
        })
    }

    /// Every folder a harness manages itself (its spec's `managed` folders below each resolved
    /// root), whichever harness declares it. Kitling never adopts, moves, removes, or delivers
    /// into anything inside them.
    #[must_use]
    pub fn harness_managed_folders(&self) -> HarnessManagedFolders {
        let lexical = HarnessRegistry::current()
            .specs()
            .flat_map(|spec| {
                spec.roots.iter().flat_map(|(name, root)| {
                    let resolved = self.root(&spec.id, name);
                    root.managed
                        .iter()
                        .filter_map(move |folder| resolved.map(|root| root.join(folder)))
                })
            })
            .collect::<Vec<_>>();
        let resolved = lexical
            .iter()
            .filter_map(|folder| std::fs::canonicalize(folder).ok())
            .filter(|folder| !lexical.contains(folder))
            .collect::<Vec<_>>();
        HarnessManagedFolders { lexical, resolved }
    }

    #[must_use]
    pub fn is_harness_managed_source(&self, source: &NativeSourceRef) -> bool {
        self.harness_managed_folders().holds_source(source)
    }
}

#[derive(Clone, Debug, Default)]
pub struct HarnessManagedFolders {
    lexical: Vec<PathBuf>,
    resolved: Vec<PathBuf>,
}

impl HarnessManagedFolders {
    #[must_use]
    pub fn is_folder(&self, path: &Path) -> bool {
        self.lexical.iter().any(|folder| folder == path)
    }

    #[must_use]
    pub fn holds(&self, path: &Path) -> bool {
        self.lexical
            .iter()
            .chain(&self.resolved)
            .any(|folder| path.starts_with(folder))
    }

    #[must_use]
    pub fn holds_source(&self, source: &NativeSourceRef) -> bool {
        self.holds(Path::new(&source.logical_path)) || self.holds(Path::new(&source.real_path))
    }
}

/// Returns the native discovery surfaces that can expose a resource through a target.
///
/// A delivery target has one primary install root, but a harness may also consume compatible
/// resources from other roots. Those discovery surfaces are intentionally kept separate from
/// install roots so a shared `.agents/` resource can be viewed without making Kitling write to
/// another harness's native surface.
#[must_use]
pub fn target_discovery_roots(
    environment: &HarnessEnvironment,
    target: &HarnessTarget,
    kind: ResourceKind,
) -> Vec<PathBuf> {
    spec(target.harness).target_discovery_roots(environment, target, kind)
}

/// Returns whether the primary install surface for a persisted target is active.
///
/// This context-free check deliberately excludes compatible discovery roots. It is used for
/// receipt identity and callers that must not infer a write destination from a shared source.
#[must_use]
pub fn target_is_active(target: &HarnessTarget) -> bool {
    target.available && (target.install_roots.is_empty() || Path::new(&target.root_path).is_dir())
}

/// Matches a persisted Native source to the target's primary install surface only.
///
/// Compatible shared roots are excluded so context-free callers cannot reinterpret a discovered
/// source as an install destination.
#[must_use]
pub fn source_matches_primary_target(
    source: &NativeSourceRef,
    target: &HarnessTarget,
    kind: ResourceKind,
) -> bool {
    target_is_active(target)
        && crate::spec::policy::source_matches_primary_target(source, target, kind)
}

/// Matches a persisted native source to a target's install or compatible discovery surface.
///
/// The source's owning harness may differ from the target when both harnesses consume the same
/// compatibility root. This is what lets Cursor, for example, use a skill physically stored in
/// the shared user `.agents/` tree.
#[must_use]
pub fn source_matches_target(
    environment: &HarnessEnvironment,
    source: &NativeSourceRef,
    target: &HarnessTarget,
    kind: ResourceKind,
) -> bool {
    spec(target.harness).source_matches_target(environment, source, target, kind)
}

/// Returns the roots within which a persisted native source may be removed.
///
/// A project source without its registered project, and a source in or through a folder a
/// harness manages itself ([`HarnessEnvironment::is_harness_managed`]), are intentionally
/// assigned no roots so destructive callers fail closed.
#[must_use]
pub fn native_source_removal_roots(
    environment: &HarnessEnvironment,
    projects: &[Project],
    source: &NativeSourceRef,
) -> Vec<PathBuf> {
    if environment.is_harness_managed_source(source) {
        return Vec::new();
    }
    match source.scope {
        Scope::User => environment.user_discovery_roots(source.harness),
        Scope::Project => source
            .project_id
            .as_deref()
            .and_then(|project_id| projects.iter().find(|project| project.id == project_id))
            .map_or_default(|project| {
                spec(source.harness).project_source_removal_roots(Path::new(&project.path))
            }),
    }
}

/// Whether a native source may be removed where it is.
///
/// A user source always may (its roots are checked by the caller); a Project source only when
/// its folder is reached from its registered Project's root through links that stay inside the
/// Project, as delivery resolves it, and `physical` (its canonical path) is where that leads.
#[must_use]
pub fn native_source_is_confined(
    projects: &[Project],
    source: &NativeSourceRef,
    physical: &Path,
) -> bool {
    if source.scope == Scope::User {
        return true;
    }
    let Some(project) = source
        .project_id
        .as_deref()
        .and_then(|project_id| projects.iter().find(|project| project.id == project_id))
    else {
        return false;
    };
    let logical = Path::new(&source.logical_path);
    let (Some(folder), Some(name)) = (logical.parent(), logical.file_name()) else {
        return false;
    };
    // Spelled as the caller's canonical path (`/private/var` for `/var`); a part already
    // removed keeps the resolved spelling.
    crate::filesystem::confinement::resolve_project_folder(Path::new(&project.path), folder)
        .is_ok_and(|folder| {
            let path = folder.join(name);
            let spelled = std::fs::canonicalize(&path)
                .or_else(|_| std::fs::canonicalize(&folder).map(|folder| folder.join(name)))
                .unwrap_or(path);
            spelled == physical
        })
}

/// Unit tests must never resolve the process HOME: a Harness environment built from it points
/// automatic delivery at the real user's Harness folders.
#[cfg(test)]
#[track_caller]
fn refuse_in_unit_tests() {
    panic!(
        "HarnessEnvironment::from_current_process() resolves the real HOME; tests must use \
         HarnessEnvironment::for_home(<temporary directory>)"
    );
}

#[cfg(not(test))]
const fn refuse_in_unit_tests() {}

fn environment_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn target(
    harness: HarnessId,
    scope: Scope,
    root_path: &Path,
    install_roots: ResourceInstallRoots,
    label: String,
    project_id: Option<String>,
) -> Option<HarnessTarget> {
    let identity = project_id.as_deref().unwrap_or("user").to_owned();
    target_with_identity(
        harness,
        scope,
        root_path,
        install_roots,
        label,
        project_id,
        &identity,
    )
}

fn target_with_identity(
    harness: HarnessId,
    scope: Scope,
    root_path: &Path,
    install_roots: ResourceInstallRoots,
    label: String,
    project_id: Option<String>,
    identity: &str,
) -> Option<HarnessTarget> {
    let available = root_path.is_dir() || install_roots.iter().any(|path| Path::new(path).is_dir());
    // A Target whose identity cannot be represented is skipped rather than delivered to under an
    // ambiguous key; spec identities and generated project ids are always valid.
    let id = domain::identifiers::TargetId::for_harness(spec(harness).wire_id(), scope, identity)
        .ok()?;
    Some(HarnessTarget {
        id,
        harness,
        scope,
        label,
        root_path: root_path.to_string_lossy().into_owned(),
        install_roots,
        project_id,
        available,
    })
}

const PROJECT_TARGET_KINDS: [ResourceKind; 4] = [
    ResourceKind::Skill,
    ResourceKind::Agent,
    ResourceKind::Command,
    ResourceKind::Instruction,
];

#[must_use]
pub fn discover_targets(
    projects: &[Project],
    environment: &HarnessEnvironment,
) -> Vec<HarnessTarget> {
    let mut user_targets = supported_harnesses()
        .into_iter()
        .flat_map(|harness| {
            let harness_name = crate::spec::display_name(harness);
            let primary_root_is_active = environment.user_configuration_exists(harness);
            environment
                .user_targets(harness)
                .into_iter()
                .enumerate()
                .filter_map(move |(index, descriptor)| {
                    let label = descriptor.label_suffix.as_deref().map_or_else(
                        || format!("{harness_name} (User)"),
                        |suffix| format!("{harness_name} (User, {suffix})"),
                    );
                    let mut user_target = target_with_identity(
                        harness,
                        Scope::User,
                        &descriptor.root_path,
                        descriptor.install_roots,
                        label,
                        None,
                        &descriptor.identity,
                    )?;
                    user_target.available = primary_root_is_active
                        && (descriptor.root_path.is_dir()
                            || !environment.user_discovery_roots(harness).is_empty());
                    Some((user_target, index == 0))
                })
        })
        .collect::<Vec<_>>();
    yield_shared_install_folders(&mut user_targets);
    let user_targets = user_targets.into_iter().map(|(target, _)| target);
    let project_targets = projects.iter().flat_map(|project| {
        supported_harnesses().into_iter().filter_map(|harness| {
            let install_roots = spec(harness).project_install_roots(Path::new(&project.path));
            // A harness with no Project folder of its own (Amp) has no Project Target: empty
            // roots would read as legacy data that takes every kind at the Project root.
            if install_roots.is_empty() {
                return None;
            }
            let mut project_target = target(
                harness,
                Scope::Project,
                Path::new(&project.path),
                install_roots,
                format!("{} in {}", crate::spec::display_name(harness), project.name),
                Some(project.id.clone()),
            )?;
            let has_supported_surface = PROJECT_TARGET_KINDS.into_iter().any(|kind| {
                spec(harness).supports_kind(kind) && project_target.supports_kind(kind)
            });
            let harness_is_available = environment.user_configuration_exists(harness)
                || project_configuration_exists(project, harness);
            project_target.available = harness_is_available && has_supported_surface;
            Some(project_target)
        })
    });
    user_targets.chain(project_targets).collect()
}

fn user_artifact_path(target: &HarnessTarget, kind: ResourceKind) -> Option<PathBuf> {
    const SLUG: &str = "{slug}";
    let root = target.install_roots.for_kind(kind)?;
    let adapter = spec(target.harness);
    let relative = match kind {
        ResourceKind::Skill => adapter.skill_path(Scope::User, SLUG),
        ResourceKind::Agent => adapter.agent_path(Scope::User, SLUG),
        ResourceKind::Command => adapter.command_path(Scope::User, SLUG).0,
        ResourceKind::Instruction => adapter.instruction_path(Scope::User, SLUG, None),
    };
    (adapter.supports_kind(kind) && !relative.is_empty()).then(|| Path::new(root).join(relative))
}

#[must_use]
pub fn skill_folder_readers(harness: HarnessId, scope: Scope) -> Vec<HarnessId> {
    spec(harness).skill_folder_readers(scope)
}

/// The project-relative folder a harness writes artifacts of `kind` into (for example
/// `.agents/skills` or `.codex/agents`), or `None` when the harness has no project path for it.
#[must_use]
pub fn project_artifact_folder(harness: HarnessId, kind: ResourceKind) -> Option<String> {
    let adapter = spec(harness);
    if !adapter.supports_kind(kind) {
        return None;
    }
    let relative = match kind {
        ResourceKind::Skill => adapter.skill_path(Scope::Project, "{slug}"),
        ResourceKind::Agent => adapter.agent_path(Scope::Project, "{slug}"),
        ResourceKind::Command => adapter.command_path(Scope::Project, "{slug}").0,
        ResourceKind::Instruction => adapter.instruction_path(Scope::Project, "{slug}", None),
    };
    if relative.is_empty() {
        return None;
    }
    let parent = Path::new(&relative).parent()?;
    let folder = parent.to_string_lossy();
    (!folder.is_empty()).then(|| folder.into_owned())
}

/// The known harness, other than `except`, whose user skills folder `folder` is or lies inside.
///
/// Whether or not it is on this Mac, the first in registry order. A harness added in Settings
/// never takes another's folder, since it already gets the Skills written there.
#[must_use]
pub fn skill_folder_owner(
    environment: &HarnessEnvironment,
    folder: &Path,
    except: Option<HarnessId>,
) -> Option<HarnessId> {
    HarnessRegistry::current()
        .harnesses()
        .filter(|harness| Some(*harness) != except)
        .find(|harness| {
            spec(*harness)
                .user_skill_folders(environment)
                .iter()
                .any(|owned| folder.starts_with(owned))
        })
}

#[must_use]
pub fn shared_skill_folder(
    harness: HarnessId,
) -> Option<engine::harness_catalog::SharedSkillFolder> {
    let readers = spec(harness).skill_folder_readers(Scope::User);
    if readers.is_empty() {
        return None;
    }
    let environment = HarnessEnvironment::resolve(HarnessRegistry::current(), "~");
    let root = environment
        .user_targets(harness)
        .into_iter()
        .next()?
        .install_roots
        .skill?;
    let skill = Path::new(&root).join(spec(harness).skill_path(Scope::User, "{slug}"));
    Some(engine::harness_catalog::SharedSkillFolder {
        folder: skill.parent()?.to_string_lossy().into_owned(),
        readers,
    })
}

/// Two available user Targets never write one place. A Target whose install path for a kind is
/// one another available Target already writes stops taking that kind, and a Target left with no
/// kind of its own is unavailable. A Harness's primary Target (its first) owns before any
/// secondary one, then built-in order: Codex's user Target keeps `~/.agents/skills` while a
/// Shared Agents Target that resolves the same folder steps aside.
fn yield_shared_install_folders(targets: &mut [(HarnessTarget, bool)]) {
    let mut order = (0..targets.len()).collect::<Vec<_>>();
    order.sort_by_key(|&index| !targets[index].1);
    let mut claimed = Vec::<PathBuf>::new();
    for index in order {
        let target = &mut targets[index].0;
        if !target.available {
            continue;
        }
        let (taken, own): (Vec<_>, Vec<_>) = PROJECT_TARGET_KINDS
            .into_iter()
            .filter_map(|kind| user_artifact_path(target, kind).map(|path| (kind, path)))
            .partition(|(_, path)| claimed.contains(path));
        if !taken.is_empty() && own.is_empty() {
            target.available = false;
            continue;
        }
        for (kind, _) in taken {
            let roots = &mut target.install_roots;
            match kind {
                ResourceKind::Skill => roots.skill = None,
                ResourceKind::Agent => roots.agent = None,
                ResourceKind::Command => roots.command = None,
                ResourceKind::Instruction => roots.instruction = None,
            }
        }
        claimed.extend(own.into_iter().map(|(_, path)| path));
    }
}

fn project_configuration_exists(project: &Project, harness: HarnessId) -> bool {
    spec(harness).project_configuration_exists(Path::new(&project.path))
}

fn count_as_u64(count: usize) -> u64 {
    u64::try_from(count).unwrap_or(u64::MAX)
}

#[derive(Default)]
struct HarnessCounts {
    discovered: usize,
    tracked: usize,
    attention: usize,
}

fn harness_summaries(
    snapshot: &LibrarySnapshot,
    environment: &HarnessEnvironment,
) -> Vec<HarnessSummary> {
    let mut counts = HashMap::<HarnessId, HarnessCounts>::new();
    let mut discovered_by = Vec::new();
    for resource in &snapshot.resources {
        discovered_by.clear();
        for source in &resource.sources {
            let entry = counts.entry(source.harness).or_default();
            // A Resource counts once per Harness however many live sources it has there. A
            // missing one settles on its own, so it needs no attention.
            if source.status != SourceStatus::Missing && !discovered_by.contains(&source.harness) {
                discovered_by.push(source.harness);
                entry.discovered += 1;
            }
        }
    }
    for installation in &snapshot.installation_receipts {
        let entry = counts.entry(installation.harness).or_default();
        entry.tracked += 1;
        if installation.status != InstallationStatus::InSync {
            entry.attention += 1;
        }
    }

    supported_harnesses()
        .into_iter()
        .map(|harness| {
            let available = environment.user_configuration_exists(harness)
                || snapshot
                    .projects
                    .iter()
                    .any(|project| project_configuration_exists(project, harness));
            let counts = counts.remove(&harness).unwrap_or_default();
            let attention_count = count_as_u64(counts.attention);
            let status = if !available {
                HarnessSummaryStatus::Unavailable
            } else if attention_count > 0 {
                HarnessSummaryStatus::Attention
            } else {
                HarnessSummaryStatus::Ready
            };
            HarnessSummary {
                harness,
                name: crate::spec::display_name(harness).into(),
                available,
                discovered_count: count_as_u64(counts.discovered),
                tracked_count: count_as_u64(counts.tracked),
                attention_count,
                status,
            }
        })
        .collect()
}

/// Resolves a linked owner's target from the environment rather than trusting receipt paths.
///
/// User owners come from the environment's user targets; project owners must share the alias
/// target's project root and identity.
pub(crate) fn linked_owner_target(
    environment: &HarnessEnvironment,
    alias: &HarnessTarget,
    owner_target_id: &str,
) -> Option<HarnessTarget> {
    match alias.scope {
        Scope::User => discover_targets(&[], environment)
            .into_iter()
            .find(|target| target.id == owner_target_id),
        Scope::Project => {
            let project_id = alias.project_id.clone()?;
            let root = Path::new(&alias.root_path);
            supported_harnesses()
                .into_iter()
                .filter_map(|harness| {
                    target(
                        harness,
                        Scope::Project,
                        root,
                        spec(harness).project_install_roots(root),
                        String::new(),
                        Some(project_id.clone()),
                    )
                })
                .find(|target| target.id == owner_target_id)
        }
    }
}

/// Each harness one of whose available user Targets now resolves a different folder than
/// `stored`, the Targets the Library recorded at its last publication.
///
/// That is a folder an environment variable chose then and does not now, or the other way round.
#[must_use]
pub fn changed_user_target_roots(
    stored: &[HarnessTarget],
    environment: &HarnessEnvironment,
) -> Vec<engine::harness_catalog::TargetRootChange> {
    let current = discover_targets(&[], environment);
    let mut changes = Vec::<engine::harness_catalog::TargetRootChange>::new();
    for previous in stored.iter().filter(|target| target.scope == Scope::User) {
        let Some(now) = current
            .iter()
            .find(|target| target.id == previous.id && target.available)
        else {
            continue;
        };
        if now.root_path == previous.root_path
            || changes.iter().any(|change| change.harness == now.harness)
        {
            continue;
        }
        changes.push(engine::harness_catalog::TargetRootChange {
            harness: now.harness,
            previous: environment.spelled_from_home(Path::new(&previous.root_path)),
            current: environment.spelled_from_home(Path::new(&now.root_path)),
        });
    }
    changes
}

pub fn apply_harness_inventory(snapshot: &mut LibrarySnapshot, environment: &HarnessEnvironment) {
    snapshot.targets = discover_targets(&snapshot.projects, environment);
    snapshot.harnesses = harness_summaries(snapshot, environment);
}

#[cfg(test)]
mod tests;
