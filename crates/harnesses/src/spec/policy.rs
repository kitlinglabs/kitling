//! Spec-driven harness policy.
//!
//! Every per-harness decision — native roots, layouts, install paths, formats, invocation
//! fields, supplemental files — is read from the harness's declarative [`HarnessSpec`] and
//! rendered through its [`FormatCodec`](crate::spec::codec::FormatCodec)s.

pub mod shared;

use shared::DiscoveryLayout;

use std::path::{Component, Path, PathBuf};

use domain::{
    discovery::DiscoveryFile,
    harness::HarnessId,
    installation::{HarnessTarget, ResourceInstallRoots},
    resource::{
        Compatibility, InstructionConfig, InvocationPolicy, InvocationSetting, NativeSourceRef,
        RepresentationFormat, Resource, ResourceKind, Scope,
    },
};

use crate::filesystem::inspection::path_belongs_to_root;
use crate::filesystem::paths_equivalent;
use crate::inventory::{DetectionWatchRoot, HarnessEnvironment};
use crate::spec::codec::{self, Field, codec_or_passthrough};
use crate::spec::{
    CreatePolicy, FieldTemplate, HarnessSpec, LayoutSpec, PRIMARY_ROOT, RootRef, ScopePaths,
    UserInvocationField, resolve,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserTarget {
    pub root_path: PathBuf,
    pub install_roots: ResourceInstallRoots,
    pub identity: String,
    pub label_suffix: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessDocument {
    pub content: String,
    pub media_type: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrontmatterField<'a> {
    pub name: &'a str,
    pub value: Option<&'a str>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SupplementalFile<'a> {
    pub relative_path: &'a str,
    pub content: Vec<u8>,
    pub media_type: &'a str,
    pub create_if_missing: bool,
}

const DEFAULT_AGENT_NOTE: &str = "Rendered as a native custom-agent definition.";

fn expand_for(template: &str, resource: &Resource) -> String {
    resolve::expand(template, &|name| match name {
        "slug" => resource.slug.to_string(),
        "slug_snake" => resource.slug.replace('-', "_"),
        "name" => resource.name.clone(),
        "description" => resource.description.clone(),
        "instructions" => shared::agent_instructions(resource),
        "content" => shared::command_body(resource)
            .unwrap_or_else(|| resource.entrypoint_content.trim().to_owned()),
        "allow_model_invocation" => resource
            .invocation_policy
            .allow_model_invocation
            .to_string(),
        _ => String::new(),
    })
}

fn expand_slug(template: &str, slug: &str) -> String {
    resolve::expand(template, &|name| match name {
        "slug" => slug.to_owned(),
        "slug_snake" => slug.replace('-', "_"),
        _ => String::new(),
    })
}

fn expand_fields<'a>(fields: &'a [FieldTemplate], resource: &Resource) -> Vec<Field<'a>> {
    fields
        .iter()
        .map(|field| Field {
            key: &field.key,
            value: field
                .value
                .as_deref()
                .or(field.raw.as_deref())
                .map(|template| expand_for(template, resource)),
            raw: field.raw.is_some(),
        })
        .collect()
}

fn scope_path(paths: &ScopePaths, scope: Scope) -> &str {
    match scope {
        Scope::User => &paths.user,
        Scope::Project => paths.project.as_deref().unwrap_or_default(),
    }
}

fn user_invocation_value(field: &UserInvocationField, setting: InvocationSetting) -> Option<&str> {
    match setting {
        InvocationSetting::Allow => field.allow.as_deref(),
        InvocationSetting::Deny => field.deny.as_deref(),
        InvocationSetting::Inherit => field.inherit.as_deref(),
    }
}

impl HarnessSpec {
    #[must_use]
    pub(crate) fn wire_id(&self) -> &str {
        &self.id
    }

    fn root<'e>(&self, environment: &'e HarnessEnvironment, name: &str) -> Option<&'e Path> {
        environment.root(&self.id, name)
    }

    /// Resolves a root an install override names; [`PLUGIN_ROOT`] is the plugin folder inside
    /// the `config` root, so the two never disagree.
    fn install_root(&self, environment: &HarnessEnvironment, name: &str) -> Option<PathBuf> {
        if name == super::PLUGIN_ROOT {
            return self.plugin_folder(environment);
        }
        self.root(environment, name).map(Path::to_path_buf)
    }

    #[must_use]
    pub(crate) fn plugin_folder(&self, environment: &HarnessEnvironment) -> Option<PathBuf> {
        let plugin = self.active_plugin(environment)?;
        Some(self.configuration_root(environment)?.join(&plugin.path))
    }

    #[must_use]
    pub(crate) fn active_plugin(
        &self,
        environment: &HarnessEnvironment,
    ) -> Option<super::UserPluginSpec> {
        let plugin = self.user.plugin.as_ref()?;
        let name = environment.plugin_name();
        let path = Path::new(&plugin.path)
            .parent()
            .map_or_else(|| PathBuf::from(&name), |parent| parent.join(&name));
        Some(super::UserPluginSpec {
            path: path.to_string_lossy().into_owned(),
            name,
            manifest: plugin.manifest.clone(),
        })
    }

    #[must_use]
    pub(crate) fn configuration_root<'e>(
        &self,
        environment: &'e HarnessEnvironment,
    ) -> Option<&'e Path> {
        self.root(environment, PRIMARY_ROOT)
    }

    #[must_use]
    pub(crate) fn user_configuration_exists(&self, environment: &HarnessEnvironment) -> bool {
        self.configuration_root(environment)
            .is_some_and(Path::is_dir)
    }

    /// Whether this harness is actually installed on this Mac (pure `stat` checks; never runs a
    /// binary).
    ///
    /// Specs with no `[detect]` signals (user-defined custom harnesses) fall back to checking
    /// whether their primary `config` root directory exists. An explicit config environment
    /// override (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, …) pointing at an existing directory also
    /// counts as installed.
    #[must_use]
    pub(crate) fn is_installed(&self, environment: &HarnessEnvironment) -> bool {
        if self.detect.is_empty() {
            return self.user_configuration_exists(environment);
        }
        if environment.has_explicit_configuration_root(&self.id)
            && self.user_configuration_exists(environment)
        {
            return true;
        }
        self.detect
            .commands
            .iter()
            .any(|command| environment.has_installed_command(command))
            || self
                .detect
                .apps
                .iter()
                .any(|app| environment.has_installed_app(app))
            || self
                .detect
                .extensions
                .iter()
                .any(|prefix| environment.has_installed_extension(prefix))
    }

    /// Filesystem paths whose changes can alter whether this harness is detected or ready for
    /// delivery.
    #[must_use]
    pub(crate) fn detection_watch_roots(
        &self,
        environment: &HarnessEnvironment,
    ) -> Vec<DetectionWatchRoot> {
        let mut roots = Vec::new();
        if let Some(config) = self.configuration_root(environment) {
            roots.push(DetectionWatchRoot::presence(config.to_path_buf()));
        }
        for command in &self.detect.commands {
            roots.extend(environment.command_watch_paths(command));
        }
        for app in &self.detect.apps {
            roots.extend(
                environment
                    .app_watch_paths(app)
                    .into_iter()
                    .map(DetectionWatchRoot::presence),
            );
        }
        if !self.detect.extensions.is_empty() {
            roots.extend(
                environment
                    .extension_watch_dirs()
                    .into_iter()
                    .map(DetectionWatchRoot::entries),
            );
        }
        roots
    }

    fn resolve_root_refs(
        &self,
        environment: &HarnessEnvironment,
        refs: &[RootRef],
    ) -> Vec<PathBuf> {
        let primary_is_dir = self.user_configuration_exists(environment);
        let mut roots: Vec<PathBuf> = Vec::new();
        for reference in refs {
            let Some(path) = self.root(environment, &reference.root) else {
                continue;
            };
            if (reference.require_dir && !path.is_dir())
                || (reference.when_primary_dir && !primary_is_dir)
                || (self.user.dedupe && roots.iter().any(|root| root == path))
            {
                continue;
            }
            roots.push(path.to_path_buf());
        }
        roots
    }

    #[must_use]
    pub(crate) fn user_discovery_roots(&self, environment: &HarnessEnvironment) -> Vec<PathBuf> {
        if self.user.require_primary_dir && !self.user_configuration_exists(environment) {
            return Vec::new();
        }
        self.resolve_root_refs(environment, &self.user.discover)
    }

    #[must_use]
    pub(crate) fn user_watch_roots(&self, environment: &HarnessEnvironment) -> Vec<PathBuf> {
        if self.configuration_root(environment).is_none() {
            return Vec::new();
        }
        self.resolve_root_refs(environment, &self.user.watch)
    }

    #[cfg(test)]
    pub(crate) fn user_target(
        &self,
        environment: &HarnessEnvironment,
    ) -> Option<(PathBuf, ResourceInstallRoots)> {
        let primary = self.user.targets.first()?;
        self.user_targets(environment)
            .into_iter()
            .find(|target| target.identity == primary.identity)
            .map(|target| (target.root_path, target.install_roots))
    }

    #[must_use]
    pub(crate) fn user_targets(&self, environment: &HarnessEnvironment) -> Vec<UserTarget> {
        let primary_root = self
            .user
            .targets
            .first()
            .and_then(|target| self.root(environment, &target.root));
        let primary_is_dir = self.user_configuration_exists(environment);
        let mut targets = Vec::new();
        for (index, target) in self.user.targets.iter().enumerate() {
            let Some(root) = self.root(environment, &target.root) else {
                continue;
            };
            if (target.require_dir && !root.is_dir())
                || (target.require_primary_dir && !primary_is_dir)
                || (index > 0 && primary_root == Some(root))
            {
                continue;
            }
            let kinds = target.kinds.as_deref().unwrap_or(&self.kinds);
            // `None` means an override root is unresolved, which drops the whole target.
            let install_root = |kind: ResourceKind, name: Option<&String>| {
                if !kinds.contains(&kind) {
                    return Some(None);
                }
                let path = match name {
                    Some(name) => self.install_root(environment, name)?,
                    None => root.to_path_buf(),
                };
                Some(Some(path.to_string_lossy().into_owned()))
            };
            let (Some(skill), Some(agent), Some(command), Some(instruction)) = (
                install_root(ResourceKind::Skill, target.install.skill.as_ref()),
                install_root(ResourceKind::Agent, target.install.agent.as_ref()),
                install_root(ResourceKind::Command, target.install.command.as_ref()),
                install_root(
                    ResourceKind::Instruction,
                    target.install.instruction.as_ref(),
                ),
            ) else {
                continue;
            };
            targets.push(UserTarget {
                root_path: root.to_path_buf(),
                install_roots: ResourceInstallRoots {
                    skill,
                    agent,
                    command,
                    instruction,
                    name_prefix: Some(environment.plugin_name()),
                },
                identity: target.identity.clone(),
                label_suffix: target.label_suffix.clone(),
            });
        }
        targets
    }

    /// Validation rejects any reference to an undefined layout, so the lookup cannot miss.
    fn layout(&self, name: &str, root: &Path) -> DiscoveryLayout {
        build_layout(&self.layouts[name], root)
    }

    #[must_use]
    pub(crate) fn user_layout(
        &self,
        environment: &HarnessEnvironment,
        root: &Path,
    ) -> DiscoveryLayout {
        let name = self
            .user
            .layouts
            .iter()
            .find(|reference| match (&reference.root, &reference.dir_name) {
                (Some(named), _) => self.root(environment, named) == Some(root),
                (None, Some(dir_name)) => {
                    root.file_name().and_then(|name| name.to_str()) == Some(dir_name.as_str())
                }
                (None, None) => false,
            })
            .map_or(&self.user.default_layout, |reference| &reference.layout);
        self.layout(name, root)
    }

    #[must_use]
    pub(crate) fn project_layouts(&self, root: &Path) -> Vec<DiscoveryLayout> {
        self.project
            .layouts
            .iter()
            .map(|reference| {
                let layout_root = reference
                    .prefix
                    .as_ref()
                    .map_or_else(|| root.to_path_buf(), |prefix| root.join(prefix));
                let name = match (&reference.require_dir, &reference.otherwise) {
                    (Some(required), Some(otherwise)) if !root.join(required).is_dir() => otherwise,
                    _ => &reference.layout,
                };
                self.layout(name, &layout_root)
            })
            .collect()
    }

    #[must_use]
    pub(crate) fn target_discovery_roots(
        &self,
        environment: &HarnessEnvironment,
        target: &HarnessTarget,
        kind: ResourceKind,
    ) -> Vec<PathBuf> {
        let layouts = match target.scope {
            Scope::User => self
                .user_discovery_roots(environment)
                .into_iter()
                .map(|root| self.user_layout(environment, &root))
                .collect::<Vec<_>>(),
            Scope::Project => self.project_layouts(Path::new(&target.root_path)),
        };
        let mut roots = layouts
            .iter()
            .flat_map(|layout| discovery_roots_for_kind(layout, kind))
            .filter(|root| !root.as_os_str().is_empty())
            .collect::<Vec<_>>();
        roots.sort();
        roots.dedup();
        roots
    }

    #[must_use]
    pub(crate) fn source_matches_target(
        &self,
        environment: &HarnessEnvironment,
        source: &NativeSourceRef,
        target: &HarnessTarget,
        kind: ResourceKind,
    ) -> bool {
        // A Missing copy is gone, and a harness-managed one is the harness's: neither is ever
        // delivered into.
        if !target.available
            || !self.supports_kind(kind)
            || source.scope != target.scope
            || source.project_id != target.project_id
            || source.status == domain::resource::SourceStatus::Missing
        {
            return false;
        }

        let exact_target_match = source_matches_primary_target(source, target, kind);
        // A Target that installs into Kitling's plugin counts only the plugin's copy: the
        // user's own folder beside it holds their copy, which Kitling moves into the plugin.
        let matches = if self.installs_into_plugin(target.scope, kind) {
            exact_target_match
        } else {
            exact_target_match
                || self
                    .target_discovery_roots(environment, target, kind)
                    .iter()
                    .any(|root| source_path_belongs_to_root(source, root))
        };
        // Resolving the harness-managed folders reads the filesystem: only a match needs it.
        matches && !environment.is_harness_managed_source(source)
    }

    #[must_use]
    pub fn is_in_plugin(&self, environment: &HarnessEnvironment, path: &Path) -> bool {
        self.plugin_folder(environment)
            .is_some_and(|folder| path.starts_with(folder))
    }

    #[must_use]
    pub fn installs_into_plugin(&self, scope: Scope, kind: ResourceKind) -> bool {
        scope == Scope::User
            && self.user.plugin.is_some()
            && self.user.targets.iter().any(|target| {
                target.install.for_kind(kind).map(String::as_str) == Some(super::PLUGIN_ROOT)
            })
    }

    #[must_use]
    pub(crate) fn project_configuration_exists(&self, root: &Path) -> bool {
        self.project
            .config_dirs
            .iter()
            .any(|directory| root.join(directory).is_dir())
    }

    #[must_use]
    pub(crate) fn project_install_roots(&self, root: &Path) -> ResourceInstallRoots {
        let root = root.to_string_lossy().into_owned();
        let declares =
            |paths: Option<&ScopePaths>| paths.is_some_and(|paths| paths.project.is_some());
        let for_kind =
            |kind, declared: bool| (self.supports_kind(kind) && declared).then(|| root.clone());
        ResourceInstallRoots {
            skill: for_kind(
                ResourceKind::Skill,
                declares(self.skill.as_ref().map(|skill| &skill.paths)),
            ),
            agent: for_kind(
                ResourceKind::Agent,
                declares(self.agent.as_ref().map(|agent| &agent.paths)),
            ),
            command: for_kind(ResourceKind::Command, true),
            instruction: for_kind(
                ResourceKind::Instruction,
                declares(
                    self.instruction
                        .as_ref()
                        .map(|instruction| &instruction.paths),
                ),
            ),
            name_prefix: None,
        }
    }

    #[must_use]
    pub(crate) fn project_source_removal_roots(&self, root: &Path) -> Vec<PathBuf> {
        self.project
            .removal_roots
            .iter()
            .map(|directory| root.join(directory))
            .collect()
    }

    /// Where a Skill `slug` is delivered, relative to the Target's install root.
    #[must_use]
    pub fn skill_path(&self, scope: Scope, slug: &str) -> String {
        self.skill.as_ref().map_or_else(String::new, |skill| {
            expand_slug(scope_path(&skill.paths, scope), slug)
        })
    }

    #[must_use]
    pub(crate) fn skill_folder_readers(&self, scope: Scope) -> Vec<HarnessId> {
        match (scope, &self.skill) {
            (Scope::User, Some(skill)) => skill.user_readers.clone(),
            (Scope::Project, Some(skill)) => skill.project_readers.clone(),
            _ => Vec::new(),
        }
    }

    #[must_use]
    pub(crate) fn user_skill_folders(&self, environment: &HarnessEnvironment) -> Vec<PathBuf> {
        let mut folders = Vec::new();
        if !self.supports_kind(ResourceKind::Skill) {
            return folders;
        }
        for reference in &self.user.discover {
            let Some(root) = self.root(environment, &reference.root) else {
                continue;
            };
            let layout = self.user_layout(environment, root);
            folders.push(layout.skill_root);
            folders.extend(layout.additional_skill_roots);
        }
        for target in self.user_targets(environment) {
            if let Some(root) = target.install_roots.skill {
                let skill = Path::new(&root).join(self.skill_path(Scope::User, "{slug}"));
                folders.extend(skill.parent().map(Path::to_path_buf));
            }
        }
        folders.sort();
        folders.dedup();
        folders
    }

    #[must_use]
    pub(crate) fn agent_path(&self, scope: Scope, slug: &str) -> String {
        self.agent.as_ref().map_or_else(String::new, |agent| {
            expand_slug(scope_path(&agent.paths, scope), slug)
        })
    }

    #[must_use]
    pub(crate) fn command_path(&self, scope: Scope, slug: &str) -> (String, bool) {
        self.command.as_ref().map_or_else(
            || (String::new(), false),
            |command| {
                let target = match scope {
                    Scope::User => &command.user,
                    Scope::Project => &command.project,
                };
                (expand_slug(&target.path, slug), target.as_skill)
            },
        )
    }

    #[must_use]
    pub(crate) fn instruction_path(
        &self,
        scope: Scope,
        slug: &str,
        config: Option<&InstructionConfig>,
    ) -> String {
        let Some(instruction) = &self.instruction else {
            return String::new();
        };
        let fallback = expand_slug(scope_path(&instruction.paths, scope), slug);
        if !instruction.configurable_path {
            return fallback;
        }
        let Some(path) = config.and_then(|config| config.relative_path.as_deref()) else {
            return fallback;
        };
        let path = Path::new(path);
        if path.is_absolute()
            || path.components().next().is_none()
            || !path
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
        {
            return fallback;
        }
        path.to_string_lossy().into_owned()
    }

    #[must_use]
    pub(crate) fn agent_document(&self, resource: &Resource) -> Option<HarnessDocument> {
        let agent = self.agent.as_ref()?;
        let content = if resource.format == agent.native_format {
            resource.entrypoint_content.clone()
        } else {
            let body = agent
                .body
                .as_deref()
                .map(|template| expand_for(template, resource));
            codec_or_passthrough(&agent.codec)
                .render(&expand_fields(&agent.fields, resource), body.as_deref())
        };
        Some(HarnessDocument {
            content,
            media_type: agent.media_type.clone(),
        })
    }

    #[must_use]
    pub(crate) fn command_document(&self, resource: &Resource) -> String {
        let Some(command) = &self.command else {
            return resource.entrypoint_content.clone();
        };
        if command.native_format == Some(resource.format) {
            return resource.entrypoint_content.clone();
        }
        if command.codec == codec::PASSTHROUGH {
            // The file is the entrypoint, without a header that is another Harness's way of
            // writing the Resource's own fields.
            return shared::command_body(resource).map_or_else(
                || resource.entrypoint_content.clone(),
                |body| format!("{body}\n"),
            );
        }
        let body = command
            .body
            .as_deref()
            .map(|template| expand_for(template, resource));
        codec_or_passthrough(&command.codec)
            .render(&expand_fields(&command.fields, resource), body.as_deref())
    }

    #[must_use]
    pub(crate) fn invocation_policy_fields(
        &self,
        policy: InvocationPolicy,
    ) -> Vec<FrontmatterField<'_>> {
        let mut fields = Vec::new();
        if let Some(model) = &self.invocation.model {
            fields.push(FrontmatterField {
                name: &model.key,
                value: if policy.allow_model_invocation {
                    model.allowed.as_deref()
                } else {
                    model.denied.as_deref()
                },
            });
        }
        if let Some(user) = &self.invocation.user
            && let Some(value) = user_invocation_value(user, policy.user)
        {
            fields.push(FrontmatterField {
                name: &user.key,
                value: Some(value),
            });
        }
        fields
    }

    #[must_use]
    pub(crate) fn command_skill_default_fields(
        &self,
        policy: InvocationPolicy,
    ) -> Vec<FrontmatterField<'_>> {
        self.invocation
            .command_skill_user
            .iter()
            .filter_map(|field| {
                user_invocation_value(field, policy.user).map(|value| FrontmatterField {
                    name: &field.key,
                    value: Some(value),
                })
            })
            .collect()
    }

    #[must_use]
    pub(crate) fn supplemental_skill_files(
        &self,
        resource: &Resource,
    ) -> Vec<SupplementalFile<'_>> {
        let Some(skill) = &self.skill else {
            return Vec::new();
        };
        skill
            .supplemental
            .iter()
            .map(|supplemental| SupplementalFile {
                relative_path: &supplemental.path,
                content: codec_or_passthrough(&supplemental.codec)
                    .render(&expand_fields(&supplemental.fields, resource), None)
                    .into_bytes(),
                media_type: &supplemental.media_type,
                create_if_missing: match supplemental.create_if_missing {
                    CreatePolicy::Always => true,
                    CreatePolicy::Never => false,
                    CreatePolicy::ModelInvocationDenied => {
                        !resource.invocation_policy.allow_model_invocation
                    }
                },
            })
            .collect()
    }

    #[must_use]
    pub(crate) fn merge_supplemental_skill_file(
        &self,
        resource: &Resource,
        relative_path: &str,
        existing: &[u8],
        replacement: Vec<u8>,
    ) -> Vec<u8> {
        let Some(supplemental) = self.skill.as_ref().and_then(|skill| {
            skill
                .supplemental
                .iter()
                .find(|supplemental| supplemental.path == relative_path)
        }) else {
            return replacement;
        };
        let Ok(content) = std::str::from_utf8(existing) else {
            return replacement;
        };
        codec_or_passthrough(&supplemental.codec)
            .merge_preserving_unknown(content, &expand_fields(&supplemental.fields, resource))
            .into_bytes()
    }

    /// Whether this harness's artifacts can tell it a Resource of `kind` is not for the model.
    ///
    /// A harness told so leaves the Resource out of the list it gives the model at session start
    /// (Claude Code `disable-model-invocation`, Codex `policy.allow_implicit_invocation`), so the
    /// Resource costs no startup context there.
    #[must_use]
    pub fn can_deny_model_invocation(&self, kind: ResourceKind) -> bool {
        let model_denied = self
            .invocation
            .model
            .as_ref()
            .is_some_and(|model| model.denied.is_some());
        match kind {
            ResourceKind::Skill => {
                model_denied
                    || self.skill.as_ref().is_some_and(|skill| {
                        skill
                            .supplemental
                            .iter()
                            .any(|supplemental| supplemental.model_invocation_key.is_some())
                    })
            }
            ResourceKind::Command => model_denied,
            _ => false,
        }
    }

    #[must_use]
    pub(crate) fn default_command_model_invocation(&self) -> bool {
        self.invocation
            .model
            .as_ref()
            .is_some_and(|model| model.allowed.is_none())
    }

    #[must_use]
    pub(crate) fn default_skill_model_invocation(&self, files: &[DiscoveryFile]) -> bool {
        let Some((supplemental, key)) = self.skill.as_ref().and_then(|skill| {
            skill.supplemental.iter().find_map(|supplemental| {
                supplemental
                    .model_invocation_key
                    .as_deref()
                    .map(|key| (supplemental, key))
            })
        }) else {
            return true;
        };
        files
            .iter()
            .find(|file| file.manifest.relative_path == supplemental.path)
            .and_then(|file| std::str::from_utf8(&file.content).ok())
            .and_then(|content| {
                codec_or_passthrough(&supplemental.codec)
                    .metadata_values(content, key)
                    .into_iter()
                    .find_map(|value| match value.as_str() {
                        "true" => Some(true),
                        "false" => Some(false),
                        _ => None,
                    })
            })
            .unwrap_or(true)
    }

    #[must_use]
    pub(crate) fn is_native_agent_format(&self, format: RepresentationFormat) -> bool {
        self.agent
            .as_ref()
            .is_some_and(|agent| agent.native_format == format)
    }

    #[must_use]
    pub(crate) fn agent_compatibility(&self, exact_native_format: bool) -> Compatibility {
        self.agent.as_ref().map_or(Compatibility::Exact, |agent| {
            if exact_native_format {
                agent.compatibility
            } else {
                agent.mapped_compatibility.unwrap_or(agent.compatibility)
            }
        })
    }

    #[must_use]
    pub(crate) fn agent_note(&self, exact_native_format: bool) -> &str {
        self.agent.as_ref().map_or(DEFAULT_AGENT_NOTE, |agent| {
            if exact_native_format {
                &agent.note
            } else {
                agent.mapped_note.as_deref().unwrap_or(&agent.note)
            }
        })
    }

    #[must_use]
    pub(crate) fn native_command_format(&self) -> Option<RepresentationFormat> {
        self.command
            .as_ref()
            .and_then(|command| command.native_format)
    }

    #[must_use]
    pub(crate) fn command_compatibility(&self) -> Compatibility {
        self.command
            .as_ref()
            .map_or(Compatibility::Unsupported, |command| command.compatibility)
    }

    #[must_use]
    pub(crate) fn command_note(&self, scope: Scope) -> &str {
        self.command.as_ref().map_or("", |command| match scope {
            Scope::User => &command.user.note,
            Scope::Project => &command.project.note,
        })
    }
}

fn build_layout(layout: &LayoutSpec, root: &Path) -> DiscoveryLayout {
    let path = |template: &str| resolve::layout_path(root, template);
    DiscoveryLayout {
        base: path(&layout.base),
        skill_root: path(&layout.skills),
        additional_skill_roots: layout
            .additional_skills
            .iter()
            .map(|template| path(template))
            .collect(),
        agent_root: layout.agents.as_deref().map_or_else(PathBuf::new, path),
        command_root: layout.commands.as_deref().map_or_else(PathBuf::new, path),
        instruction_roots: layout
            .instruction_roots
            .iter()
            .filter_map(|template| {
                if template == resolve::PARENT {
                    root.parent().map(Path::to_path_buf)
                } else {
                    Some(path(template))
                }
            })
            .collect(),
        instruction_files: layout.instruction_files.clone(),
        first_instruction_file_only: layout.first_instruction_file_only,
        direct_child_skills: layout.direct_child_skills,
        root_markdown_skills: layout.root_markdown_skills,
        skip_system_skills: layout.skip_system_skills,
        scan_agents: layout.scan_agents,
        scan_commands: layout.scan_commands,
        agent_format: layout.agent_format,
        command_format: layout.command_format.unwrap_or(layout.agent_format),
        agent_extension: layout.agent_extension.clone(),
        command_extension: layout.command_extension.clone(),
    }
}

fn discovery_roots_for_kind(layout: &DiscoveryLayout, kind: ResourceKind) -> Vec<PathBuf> {
    match kind {
        ResourceKind::Skill => std::iter::once(layout.skill_root.clone())
            .chain(layout.additional_skill_roots.iter().cloned())
            .collect(),
        ResourceKind::Agent if layout.scan_agents => vec![layout.agent_root.clone()],
        ResourceKind::Command if layout.scan_commands => vec![layout.command_root.clone()],
        ResourceKind::Instruction => layout.instruction_roots.clone(),
        ResourceKind::Agent | ResourceKind::Command => Vec::new(),
    }
}

fn source_path_matches_root(source: &NativeSourceRef, root: &Path) -> bool {
    path_belongs_to_root(Path::new(&source.logical_path), root)
        && (paths_equivalent(
            Path::new(&source.logical_path),
            Path::new(&source.real_path),
        ) || path_belongs_to_root(Path::new(&source.real_path), root))
}

pub fn source_matches_primary_target(
    source: &NativeSourceRef,
    target: &HarnessTarget,
    kind: ResourceKind,
) -> bool {
    target.available
        && target.supports_kind(kind)
        && source.harness == target.harness
        && source.scope == target.scope
        && source.project_id == target.project_id
        && source_path_matches_root(source, &target.install_root(kind))
}

fn source_path_belongs_to_root(source: &NativeSourceRef, root: &Path) -> bool {
    path_belongs_to_root(Path::new(&source.logical_path), root)
        || path_belongs_to_root(Path::new(&source.real_path), root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::spec;
    use domain::harness::HarnessId;

    #[test]
    fn project_source_removal_roots_preserve_each_harness_surface() {
        let root = Path::new("/project");
        for (harness, expected) in [
            (HarnessId::ClaudeCode, vec![root.join(".claude")]),
            (
                HarnessId::Codex,
                vec![root.join(".agents"), root.join(".codex")],
            ),
            (HarnessId::Cursor, vec![root.join(".cursor")]),
            (HarnessId::OpenCode, vec![root.join(".opencode")]),
            (
                HarnessId::DeepSeek,
                vec![root.join(".dsh"), root.join(".agents")],
            ),
            (HarnessId::Pi, vec![root.join(".pi"), root.join(".agents")]),
        ] {
            assert_eq!(spec(harness).project_source_removal_roots(root), expected);
        }
    }
}
