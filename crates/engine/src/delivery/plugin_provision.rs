//! Harness plugins (sources plan, Phase 8): which Targets an enabled plugin already provides a
//! Resource to, decided from the plugin inventory the harnesses crate last observed.
//!
//! The inventory has three states, so a Target is never delivered to on a guess: before the
//! first observation completes, the Targets of a harness that loads the Resource's kind from
//! plugins wait ([`PluginTargets::deferred`]); after it, a Target is provided only by a plugin
//! member (a skill, agent, or command) the observation found.

use crate::read_models::PluginProvidedTarget;
use domain::{
    harness::HarnessId,
    identifiers::BundleDigest,
    installation::HarnessTarget,
    library::Project,
    resource::{ResourceKind, Scope},
    upstream::CommitId,
};
use std::collections::BTreeSet;
use std::path::PathBuf;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginMember {
    pub harness: HarnessId,
    /// The plugin's name in its marketplace (the install and enable key): untrusted text.
    pub plugin: String,
    pub marketplace_repository: Option<String>,
    /// The marketplace's name in the harness, the part after `@` in the plugin's id
    /// (`release-tools@acme`): untrusted text.
    pub marketplace: String,
    pub kind: ResourceKind,
    /// The member's path in the plugin: a skill's folder (`skills/release-notes`), an agent's
    /// or command's file (`agents/reviewer.md`), or `None` for a plugin that is one root skill.
    /// The same member path a marketplace source records.
    pub path: Option<String>,
    pub digest: BundleDigest,
    pub user: bool,
    pub projects: BTreeSet<PathBuf>,
    pub folder: Option<PathBuf>,
    pub commit: Option<CommitId>,
    /// The plugin version the harness records (untrusted text), when it records one.
    pub version: Option<String>,
    /// The harness's local clone of the plugin's marketplace (Claude Code's `installLocation`),
    /// only when it lies below the harness's marketplace folder through real folders.
    pub marketplace_clone: Option<PathBuf>,
    /// How the harness turns this skill off on its own, when it can (Codex's skills).
    pub switch: Option<crate::read_models::SkillSwitch>,
    /// The harness whose plugin this is, when the harness that loads it reads another harness's
    /// plugins (Cursor loads Claude Code's).
    pub from: Option<HarnessId>,
    /// Whether the plugin comes from a local marketplace bundled with the harness itself
    /// (such as Codex's `openai-bundled` or `openai-primary-runtime`): it still provides its
    /// skills, but Kitling never brings it into the Library or flags it as unfollowable.
    pub bundled: bool,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct DisabledPlugin {
    pub harness: HarnessId,
    /// The plugin's name in its marketplace: untrusted text.
    pub plugin: String,
    /// The marketplace's name in the harness: untrusted text.
    pub marketplace: String,
    pub marketplace_repository: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ObservedPlugins {
    pub members: Vec<PluginMember>,
    pub disabled: Vec<DisabledPlugin>,
    /// The harnesses whose plugin records this observation read, sorted. A plugin of any other
    /// harness is unknown, never gone: its records could not be read.
    pub read: Vec<HarnessId>,
    /// Each plugin installed and enabled at user scope (managed settings turning it off by
    /// none), by harness and the id it is known by there (`release-tools@acme`), whether or not
    /// it provides a member, sorted. Untrusted text.
    pub user_enabled: Vec<(HarnessId, String)>,
    /// Each plugin installed and enabled for a trusted Project (managed settings turning it off
    /// by none), by harness, plugin id (`release-tools@acme`), and Project path, whether or not
    /// it provides a member, sorted. Untrusted text.
    pub project_enabled: Vec<(HarnessId, String, PathBuf)>,
    /// Members of plugins the harness keeps on disk while only its account server knows
    /// whether they are on (Cursor's marketplace plugins). They never provide a Target; Kitling
    /// only says the harness may load a skill of that name ([`cached_plugin_loads`]).
    pub cached: Vec<PluginMember>,
    /// The harnesses with plugins whose skills Kitling can't read yet (Pi's packages, Kiro's
    /// powers, Cline's plugins), and how many each has.
    pub unread: Vec<(HarnessId, usize)>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum PluginInventory {
    #[default]
    NotObserved,
    Observed(ObservedPlugins),
}

impl PluginInventory {
    #[must_use]
    pub fn members(&self) -> &[PluginMember] {
        match self {
            Self::NotObserved => &[],
            Self::Observed(observed) => &observed.members,
        }
    }

    #[must_use]
    pub fn disabled(&self) -> &[DisabledPlugin] {
        match self {
            Self::NotObserved => &[],
            Self::Observed(observed) => &observed.disabled,
        }
    }

    #[must_use]
    pub fn cached(&self) -> &[PluginMember] {
        match self {
            Self::NotObserved => &[],
            Self::Observed(observed) => &observed.cached,
        }
    }

    #[must_use]
    pub fn provides(&self, kind: ResourceKind) -> bool {
        self.members().iter().any(|member| member.kind == kind)
    }
}

/// A plugin a harness has installed that Kitling may bring into the Library on its own.
///
/// It is read from the harness's own files (auto-adoption): the commit it installed, its
/// installed folder, and the harness's clone of its marketplace.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdoptionCandidate {
    pub harness: HarnessId,
    /// The plugin's name in its marketplace: untrusted text.
    pub plugin: String,
    /// The marketplace's name in the harness: untrusted text.
    pub marketplace: String,
    pub repository: String,
    pub commit: CommitId,
    pub folder: PathBuf,
    pub marketplace_clone: PathBuf,
}

impl AdoptionCandidate {
    /// The id the harness knows the plugin by (`release-tools@acme`): untrusted text.
    #[must_use]
    pub fn id(&self) -> String {
        format!("{}@{}", self.plugin, self.marketplace)
    }
}

/// A plugin a harness loads at user scope, providing at least one member.
///
/// At user scope is [`PluginMember::user`]: enabled there, and turned off by no managed setting
/// or trusted Project; a Project or local install never counts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserPlugin {
    pub harness: HarnessId,
    /// The plugin's name in its marketplace: untrusted text.
    pub plugin: String,
    /// The marketplace's name in the harness: untrusted text.
    pub marketplace: String,
    pub repository: Option<String>,
    pub commit: Option<CommitId>,
    pub folder: Option<PathBuf>,
    pub marketplace_clone: Option<PathBuf>,
}

impl UserPlugin {
    /// The id the harness knows the plugin by (`release-tools@acme`): untrusted text.
    #[must_use]
    pub fn id(&self) -> String {
        format!("{}@{}", self.plugin, self.marketplace)
    }

    /// The plugin as one Kitling brings in from the harness's own files alone: when its
    /// marketplace is a git repository and the harness records the commit it installed, one
    /// installed folder, and its clone of the marketplace.
    #[must_use]
    pub fn local(&self) -> Option<AdoptionCandidate> {
        Some(AdoptionCandidate {
            harness: self.harness,
            plugin: self.plugin.clone(),
            marketplace: self.marketplace.clone(),
            repository: self.repository.clone()?,
            commit: self.commit.clone()?,
            folder: self.folder.clone()?,
            marketplace_clone: self.marketplace_clone.clone()?,
        })
    }
}

/// The harnesses whose plugins Kitling brings into the Library. Gemini CLI's extensions name no
/// marketplace or commit to follow, so they are only read for what they provide.
pub const BRINGS_IN_FROM: [HarnessId; 2] = [HarnessId::ClaudeCode, HarnessId::Codex];

#[must_use]
pub fn user_plugins(inventory: &PluginInventory) -> Vec<UserPlugin> {
    let mut plugins = std::collections::BTreeMap::new();
    for member in inventory
        .members()
        .iter()
        .filter(|member| member.user && !member.bundled && BRINGS_IN_FROM.contains(&member.harness))
    {
        plugins
            .entry((
                member.harness,
                member.plugin.as_str(),
                member.marketplace.as_str(),
            ))
            .or_insert_with(|| UserPlugin {
                harness: member.harness,
                plugin: member.plugin.clone(),
                marketplace: member.marketplace.clone(),
                repository: member.marketplace_repository.clone(),
                commit: member.commit.clone(),
                folder: member.folder.clone(),
                marketplace_clone: member.marketplace_clone.clone(),
            });
    }
    plugins.into_values().collect()
}

/// A plugin a harness loads for a trusted Project (not at user scope), providing at least one
/// member.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectPlugin {
    pub harness: HarnessId,
    /// The plugin's name in its marketplace: untrusted text.
    pub plugin: String,
    /// The marketplace's name in the harness: untrusted text.
    pub marketplace: String,
    pub project_path: PathBuf,
    pub repository: Option<String>,
    pub commit: Option<CommitId>,
    pub folder: Option<PathBuf>,
    pub marketplace_clone: Option<PathBuf>,
}

impl ProjectPlugin {
    /// The id the harness knows the plugin by (`release-tools@acme`): untrusted text.
    #[must_use]
    pub fn id(&self) -> String {
        format!("{}@{}", self.plugin, self.marketplace)
    }

    /// The plugin as one Kitling brings in from the harness's own files alone: when its
    /// marketplace is a git repository and the harness records the commit it installed, one
    /// installed folder, and its clone of the marketplace.
    #[must_use]
    pub fn local(&self) -> Option<AdoptionCandidate> {
        Some(AdoptionCandidate {
            harness: self.harness,
            plugin: self.plugin.clone(),
            marketplace: self.marketplace.clone(),
            repository: self.repository.clone()?,
            commit: self.commit.clone()?,
            folder: self.folder.clone()?,
            marketplace_clone: self.marketplace_clone.clone()?,
        })
    }
}

#[must_use]
pub fn project_plugins(inventory: &PluginInventory) -> Vec<ProjectPlugin> {
    let mut plugins = std::collections::BTreeMap::new();
    for member in inventory.members().iter().filter(|member| {
        !member.user && !member.bundled && BRINGS_IN_FROM.contains(&member.harness)
    }) {
        for project_path in &member.projects {
            plugins
                .entry((
                    member.harness,
                    member.plugin.as_str(),
                    member.marketplace.as_str(),
                    project_path.as_path(),
                ))
                .or_insert_with(|| ProjectPlugin {
                    harness: member.harness,
                    plugin: member.plugin.clone(),
                    marketplace: member.marketplace.clone(),
                    project_path: project_path.clone(),
                    repository: member.marketplace_repository.clone(),
                    commit: member.commit.clone(),
                    folder: member.folder.clone(),
                    marketplace_clone: member.marketplace_clone.clone(),
                });
        }
    }
    plugins.into_values().collect()
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PluginAdoptionPass {
    pub adopted: usize,
    pub updated: usize,
    pub remaining: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnfollowableReason {
    NoRepository,
    NoCommit,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnfollowablePlugin {
    /// The plugin's name in its marketplace: untrusted text.
    pub plugin: String,
    /// The marketplace's name in the harness: untrusted text.
    pub marketplace: String,
    pub reason: UnfollowableReason,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HarnessPluginSummary {
    pub in_library: usize,
    pub unfollowable: Vec<UnfollowablePlugin>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct AwaitingPlugin {
    pub repository: String,
    /// The plugin's name in that marketplace: untrusted text.
    pub plugin: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HarnessPluginsReport {
    pub harnesses: Vec<(HarnessId, HarnessPluginSummary)>,
    pub awaiting_check: Vec<AwaitingPlugin>,
    /// [`ObservedPlugins::unread`].
    pub unread: Vec<(HarnessId, usize)>,
}

impl HarnessPluginsReport {
    /// How many plugins `harness` has whose skills Kitling can't read yet.
    #[must_use]
    pub fn unread(&self, harness: HarnessId) -> Option<usize> {
        self.unread
            .iter()
            .find(|(id, _)| *id == harness)
            .map(|(_, count)| *count)
    }

    #[must_use]
    pub fn unfollowable(&self, harness: HarnessId) -> usize {
        self.harnesses
            .iter()
            .find(|(id, _)| *id == harness)
            .map_or(0, |(_, summary)| summary.unfollowable.len())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamPlugin {
    pub repository: String,
    pub plugin: String,
    pub member_path: Option<String>,
}

impl UpstreamPlugin {
    fn is(&self, member: &PluginMember) -> bool {
        member.plugin == self.plugin
            && member.marketplace_repository.as_deref() == Some(self.repository.as_str())
            && self.member_path == member.path
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PluginTargets {
    pub provided: Vec<PluginProvidedTarget>,
    pub deferred: Vec<String>,
}

/// Which of `targets` an enabled plugin already provides this Resource to.
///
/// `plugin_harnesses` are the harnesses that load members of `kind` from plugins (their
/// `[plugins]` spec lists the kind); before the first observation their Targets wait. Only a
/// member of the Resource's own kind is ever matched. A user Target matches a member the user
/// enabled whose bytes are the Resource's canonical bytes (`digest`), or that is the very member
/// of the plugin the Resource follows (`upstream`). A project Target matches only a member that
/// Project enables with the same bytes. A name alone never matches: plugin members are
/// namespaced (`plugin:skill`).
#[must_use]
pub fn plugin_targets(
    inventory: &PluginInventory,
    plugin_harnesses: &[HarnessId],
    kind: ResourceKind,
    digest: &BundleDigest,
    upstream: Option<&UpstreamPlugin>,
    targets: &[HarnessTarget],
    projects: &[Project],
) -> PluginTargets {
    let members = match inventory {
        PluginInventory::NotObserved => {
            return PluginTargets {
                provided: Vec::new(),
                deferred: targets
                    .iter()
                    .filter(|target| plugin_harnesses.contains(&target.harness))
                    .map(|target| target.id.to_string())
                    .collect(),
            };
        }
        PluginInventory::Observed(observed) => &observed.members,
    };
    let provided = targets
        .iter()
        .filter_map(|target| {
            let project_path = match target.scope {
                Scope::User => None,
                Scope::Project => Some(PathBuf::from(
                    &projects
                        .iter()
                        .find(|project| Some(project.id.as_str()) == target.project_id.as_deref())?
                        .path,
                )),
            };
            let provides = |member: &PluginMember| {
                member.kind == kind
                    && project_path.as_ref().map_or_else(
                        || provides_at_user_scope(member, digest, upstream),
                        |path| member.projects.contains(path) && member.digest == *digest,
                    )
            };
            let member = members
                .iter()
                .find(|member| member.harness == target.harness && provides(member))?;
            Some(PluginProvidedTarget {
                target_id: target.id.to_string(),
                plugin: domain::trust::visible_text(&member.plugin),
                marketplace_repository: member
                    .marketplace_repository
                    .as_deref()
                    .map(domain::trust::visible_text),
                plugin_id: (target.scope == Scope::User)
                    .then(|| format!("{}@{}", member.plugin, member.marketplace)),
                switch: member
                    .switch
                    .clone()
                    .filter(|_| target.scope == Scope::User),
                from: member.from,
            })
        })
        .collect();
    PluginTargets {
        provided,
        deferred: Vec::new(),
    }
}

fn provides_at_user_scope(
    member: &PluginMember,
    digest: &BundleDigest,
    upstream: Option<&UpstreamPlugin>,
) -> bool {
    member.user
        && (member.digest == *digest || upstream.is_some_and(|upstream| upstream.is(member)))
}

/// The harnesses whose enabled plugin provides a Resource of `kind` to the user Target.
///
/// It is the rule [`plugin_targets`] applies, without naming Targets: what a Library list row
/// shows. None before the first observation.
#[must_use]
pub fn user_plugin_harnesses(
    inventory: &PluginInventory,
    kind: ResourceKind,
    digest: &BundleDigest,
    upstream: Option<&UpstreamPlugin>,
) -> Vec<HarnessId> {
    let mut harnesses = inventory
        .members()
        .iter()
        .filter(|member| member.kind == kind && provides_at_user_scope(member, digest, upstream))
        .map(|member| member.harness)
        .collect::<Vec<_>>();
    harnesses.sort();
    harnesses.dedup();
    harnesses
}

/// The plugins a harness may load a skill named like the Resource from, though Kitling can't
/// tell whether they are on ([`ObservedPlugins::cached`]).
///
/// Each plugin is listed once per harness with a user Target of the Resource. A member is
/// matched by its folder's name, the name the harness knows the skill by, compared without
/// case: the same name whatever its content.
#[must_use]
pub fn cached_plugin_loads(
    inventory: &PluginInventory,
    kind: ResourceKind,
    name: &str,
    targets: &[HarnessTarget],
) -> Vec<crate::read_models::PluginLoad> {
    let mut loads = Vec::<crate::read_models::PluginLoad>::new();
    for member in inventory.cached() {
        let member_name = member
            .path
            .as_deref()
            .and_then(|path| path.rsplit('/').next())
            .unwrap_or(&member.plugin);
        if member.kind != kind
            || !member_name.eq_ignore_ascii_case(name)
            || !targets
                .iter()
                .any(|target| target.harness == member.harness && target.scope == Scope::User)
        {
            continue;
        }
        let load = crate::read_models::PluginLoad {
            harness: member.harness,
            plugin: domain::trust::visible_text(&member.plugin),
            plugin_id: None,
            switch: None,
            from: member.from,
            unconfirmed: true,
        };
        if !loads.contains(&load) {
            loads.push(load);
        }
    }
    loads
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::identifiers::TargetId;
    use domain::installation::ResourceInstallRoots;

    fn target(harness: HarnessId) -> HarnessTarget {
        HarnessTarget {
            id: TargetId::try_new(format!("{}-user", harness.wire_value()))
                .unwrap_or_else(|error| panic!("{error}")),
            harness,
            scope: Scope::User,
            label: "Target".to_owned(),
            root_path: "/nowhere".to_owned(),
            install_roots: ResourceInstallRoots::default(),
            project_id: None,
            available: true,
        }
    }

    fn digest() -> BundleDigest {
        BundleDigest::try_new(format!("sha256:{}", "a".repeat(64)))
            .unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn before_the_first_observation_a_plugin_harness_skill_target_waits() {
        let targets = [target(HarnessId::ClaudeCode), target(HarnessId::Cursor)];
        let decided = plugin_targets(
            &PluginInventory::NotObserved,
            &[HarnessId::ClaudeCode, HarnessId::Codex],
            ResourceKind::Skill,
            &digest(),
            None,
            &targets,
            &[],
        );
        assert!(decided.provided.is_empty());
        assert_eq!(decided.deferred, ["claude-code-user"]);

        // Observed with no plugins, nothing waits.
        assert_eq!(
            plugin_targets(
                &PluginInventory::Observed(ObservedPlugins::default()),
                &[HarnessId::ClaudeCode],
                ResourceKind::Skill,
                &digest(),
                None,
                &targets,
                &[],
            ),
            PluginTargets::default()
        );
    }

    fn installed(
        harness: HarnessId,
        plugin: &str,
        repository: Option<&str>,
        path: &str,
        user: bool,
    ) -> PluginMember {
        PluginMember {
            harness,
            plugin: plugin.to_owned(),
            marketplace_repository: repository.map(str::to_owned),
            marketplace: "acme".to_owned(),
            kind: if path.starts_with("agents/") {
                ResourceKind::Agent
            } else {
                ResourceKind::Skill
            },
            path: Some(path.to_owned()),
            digest: digest(),
            user,
            projects: BTreeSet::new(),
            folder: Some(PathBuf::from(format!("/cache/{harness:?}/{plugin}"))),
            commit: None,
            version: None,
            marketplace_clone: None,
            switch: None,
            from: None,
            bundled: false,
        }
    }

    fn observed(members: Vec<PluginMember>) -> PluginInventory {
        PluginInventory::Observed(ObservedPlugins {
            members,
            ..ObservedPlugins::default()
        })
    }

    /// A plugin's agent provides an Agent with its bytes, or the Agent that follows it, and
    /// never a Resource of another kind with the same bytes.
    #[test]
    fn a_member_provides_only_a_resource_of_its_own_kind() {
        let repo = Some("github.com/acme/tools");
        let inventory = observed(vec![installed(
            HarnessId::ClaudeCode,
            "tools",
            repo,
            "agents/reviewer.md",
            true,
        )]);
        let targets = [target(HarnessId::ClaudeCode), target(HarnessId::Codex)];
        let decide = |kind, digest: &BundleDigest, upstream: Option<&UpstreamPlugin>| {
            plugin_targets(
                &inventory,
                &[HarnessId::ClaudeCode],
                kind,
                digest,
                upstream,
                &targets,
                &[],
            )
            .provided
            .into_iter()
            .map(|provided| provided.target_id)
            .collect::<Vec<_>>()
        };
        assert_eq!(
            decide(ResourceKind::Agent, &digest(), None),
            ["claude-code-user"]
        );
        assert!(decide(ResourceKind::Skill, &digest(), None).is_empty());
        assert!(decide(ResourceKind::Command, &digest(), None).is_empty());
        let other = BundleDigest::try_new(format!("sha256:{}", "b".repeat(64)))
            .unwrap_or_else(|error| panic!("{error}"));
        let follows = UpstreamPlugin {
            repository: "github.com/acme/tools".into(),
            plugin: "tools".into(),
            member_path: Some("agents/reviewer.md".into()),
        };
        assert_eq!(
            decide(ResourceKind::Agent, &other, Some(&follows)),
            ["claude-code-user"],
            "an edited Agent that follows the plugin's agent"
        );
        assert!(decide(ResourceKind::Agent, &other, None).is_empty());
        assert_eq!(
            user_plugin_harnesses(&inventory, ResourceKind::Agent, &digest(), None),
            [HarnessId::ClaudeCode]
        );
        assert!(user_plugin_harnesses(&inventory, ResourceKind::Skill, &digest(), None).is_empty());
    }

    /// A bundled harness plugin still provides its skill to its Target, while `user_plugins`
    /// leaves it out so Kitling never flags or tries to adopt it.
    #[test]
    fn a_bundled_plugin_provides_its_target_without_entering_user_plugins() {
        let mut member = installed(
            HarnessId::Codex,
            "documents",
            None,
            "skills/documents",
            true,
        );
        member.marketplace = "openai-primary-runtime".to_owned();
        member.bundled = true;
        let inventory = observed(vec![member]);
        let targets = [target(HarnessId::Codex)];
        let provided = plugin_targets(
            &inventory,
            &[HarnessId::Codex],
            ResourceKind::Skill,
            &digest(),
            None,
            &targets,
            &[],
        )
        .provided;
        assert_eq!(provided.len(), 1);
        assert_eq!(provided[0].target_id, "codex-user");
        assert!(user_plugins(&inventory).is_empty());
    }
}
